//! The link (`docs/link.md`), as a client speaks it: `runx link` registers
//! with a relay of the test's own and prints a code, a client proves its key
//! with it and checks runx's proof in turn, and each session is sealed
//! between the client and runx. The relay carries each request down runx's
//! connection as a frame, and hears nothing else: no message it could read,
//! and nothing of what waits on the person. A message tampered with, or sent
//! again, is refused.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::rc::Rc;

use runx_runtime::link::seal::{self, Ephemeral, Keys, Side, SigningKey};
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};

use crate::registry_fixture::{LoopbackRegistry, Publication};
use crate::support::{AlwaysOn, temp_root, unsigned_runx_command_at};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
type Socket = WebSocket<TcpStream>;

fn runx(root: &Path, args: &[&str]) -> std::process::Command {
    let mut command = unsigned_runx_command_at(root);
    command
        .env("RUNX_CWD", root)
        .env("RUNX_AGENT_PROVIDER", "local")
        .env("RUNX_AGENT_DIALECT", "chat_completions")
        .env(
            "RUNX_AGENT_ENDPOINT_URL",
            "http://127.0.0.1:9/v1/chat/completions",
        )
        .env("RUNX_AGENT_MODEL", "local-model")
        .env("RUNX_AGENT_AUTH_MODE", "local_none")
        .args(args);
    crate::support::isolate_project(&mut command);
    command
}

fn write_asking_loop(root: &Path) -> TestResult {
    let skill = root.join("skills/asker");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: asker\ndescription: Writes once it's approved.\n---\n\nWrites.\n",
    )?;
    fs::write(
        skill.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  write:\n    effects: ask\n    steps:\n      - id: write\n        tool: fs.write\n        inputs: {path: told.txt, contents: told}\n",
    )?;
    fs::create_dir_all(root.join("loops"))?;
    fs::write(
        root.join("loops/asking.yaml"),
        "calls: ./skills/asker#write\nbrief: Write it.\non: [{every: 1d}]\n",
    )?;
    Ok(())
}

/// The relay's side: one registration, then runx's socket.
fn relay(listener: &TcpListener) -> Result<Socket, String> {
    serve_relay(listener).map_err(|error| error.to_string())
}

// The handshake's callback returns tungstenite's own error response, large by
// its design, not by anything here.
#[allow(clippy::result_large_err)]
fn serve_relay(listener: &TcpListener) -> TestResult<Socket> {
    loop {
        let (mut stream, _) = listener.accept()?;
        let mut head = [0_u8; 4];
        stream.peek(&mut head)?;
        if &head == b"POST" {
            let mut request = vec![0_u8; 4096];
            let read = stream.read(&mut request)?;
            assert!(String::from_utf8_lossy(&request[..read]).starts_with("POST /link/homes "));
            let body = json!({"home": "home-1", "secret": "secret-1"}).to_string();
            stream.write_all(
                format!(
                    "HTTP/1.1 201 Created\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )?;
            continue;
        }
        let mut asked = None;
        let socket = tungstenite::accept_hdr(
            stream,
            |request: &tungstenite::handshake::server::Request, response| {
                asked = Some((
                    request.uri().path().to_owned(),
                    request
                        .headers()
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned),
                ));
                Ok(response)
            },
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(
            asked,
            Some((
                "/link/homes/home-1".to_owned(),
                Some("Bearer secret-1".to_owned())
            ))
        );
        return Ok(socket);
    }
}

/// `runx link` to a relay of the test's own, run with `env`: the relay's
/// tunnel to runx, once it dials, and the code it printed.
fn linked(root: &Path, env: &[(String, String)]) -> TestResult<(Tunnel, String)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = format!("http://{}", listener.local_addr()?);
    let relayed = std::thread::spawn(move || relay(&listener));
    let linked = runx(root, &["link", &address])
        .envs(env.iter().cloned())
        .output()?;
    assert!(
        linked.status.success(),
        "{}",
        String::from_utf8_lossy(&linked.stderr)
    );
    let code = String::from_utf8_lossy(&linked.stdout)
        .split_whitespace()
        .nth(1)
        .ok_or("a code")?
        .replace('-', "");
    let socket = relayed
        .join()
        .map_err(|_| "the relay failed")?
        .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?;
    Ok((Tunnel::new(socket), code))
}

fn code_digest(code: &str) -> String {
    format!(
        "sha256:{}",
        runx_contracts::hex_lower(
            ring::digest::digest(&ring::digest::SHA256, code.as_bytes()).as_ref()
        )
    )
}

/// What runx answered a request with: its status, its headers by lowercase
/// name, and its body.
struct Answered {
    status: u16,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

impl Answered {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn json(&self) -> TestResult<Value> {
        Ok(serde_json::from_slice(&self.body)?)
    }
}

/// How the test reaches runx's link: through its relay's tunnel, or straight
/// to the address runx serves.
trait Wire {
    /// One request, answered whole.
    fn ask(
        &mut self,
        method: &str,
        path: &str,
        headers: &[(&str, String)],
        body: &[u8],
    ) -> TestResult<Answered>;
    /// Open a session's stream: its answer's head, or its whole answer when
    /// it's refused.
    fn listen(&mut self, headers: &[(&str, String)]) -> TestResult<Answered>;
    /// The stream's next event, its id and data: none once it ended.
    fn event(&mut self) -> TestResult<Option<(u64, String)>>;
}

/// Events from a stream's bytes, as they arrive: each `id` and `data`,
/// comments passed over.
#[derive(Default)]
struct Events {
    partial: String,
    ready: VecDeque<Option<(u64, String)>>,
}

impl Events {
    fn take(&mut self, bytes: &[u8]) {
        self.partial.push_str(&String::from_utf8_lossy(bytes));
        while let Some(cut) = self.partial.find("\n\n") {
            let event = self.partial[..cut].to_owned();
            self.partial.drain(..cut + 2);
            let field = |name: &str| {
                event
                    .lines()
                    .find_map(|line| line.strip_prefix(name))
                    .map(|value| value.trim_start().to_owned())
            };
            if let (Some(id), Some(data)) = (field("id:"), field("data:"))
                && let Ok(id) = id.parse()
            {
                self.ready.push_back(Some((id, data)));
            }
        }
    }
}

/// The relay's end of runx's connection, as the test drives it: each request
/// a frame down it, and runx's answers, codes and stream pieces read back.
struct Tunnel {
    socket: Socket,
    next: u64,
    /// The codes runx told, by digest.
    codes: Vec<String>,
    answers: BTreeMap<u64, Value>,
    /// The request whose answer streams, and what it carried so far.
    streaming: Option<u64>,
    events: Events,
}

impl Tunnel {
    fn new(socket: Socket) -> Self {
        Self {
            socket,
            next: 1,
            codes: Vec::new(),
            answers: BTreeMap::new(),
            streaming: None,
            events: Events::default(),
        }
    }

    /// Read one frame from runx and file it. A relay hears codes, answers
    /// and a stream's pieces, and nothing else.
    fn pump(&mut self) -> TestResult {
        let Message::Text(text) = self.socket.read()? else {
            return Ok(());
        };
        let frame: Value = serde_json::from_str(&text)?;
        let number = |key: &str| frame.get(key).and_then(Value::as_u64);
        if let Some(code) = frame.get("code").and_then(Value::as_str) {
            self.codes.push(code.to_owned());
        } else if let Some(answered) = number("response") {
            self.answers.insert(answered, frame);
        } else if let Some(streamed) = number("data") {
            if self.streaming == Some(streamed) {
                let body = frame["body"].as_str().and_then(seal::decode);
                self.events
                    .take(&body.ok_or("a stream piece in base64url")?);
            }
        } else if let Some(ended) = number("end") {
            if self.streaming == Some(ended) {
                self.events.ready.push_back(None);
            }
        } else {
            return Err(format!("the relay heard a frame it shouldn't: {frame}").into());
        }
        Ok(())
    }

    /// Read until runx has told the code with `digest`.
    fn told(&mut self, digest: &str) -> TestResult {
        while !self.codes.iter().any(|code| code == digest) {
            self.pump()?;
        }
        Ok(())
    }

    /// Send request `method` `path` as a frame: its number.
    fn send(
        &mut self,
        method: &str,
        path: &str,
        headers: &[(&str, String)],
        body: &[u8],
    ) -> TestResult<u64> {
        let number = self.next;
        self.next += 1;
        let headers = headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), json!(value)))
            .collect::<serde_json::Map<_, _>>();
        self.socket.send(Message::text(
            json!({"request": number, "method": method, "path": path,
                "headers": headers, "body": seal::encode(body)})
            .to_string(),
        ))?;
        Ok(number)
    }

    /// What runx answered request `number` with, as it frames it.
    fn answer(&mut self, number: u64) -> TestResult<Answered> {
        let frame = loop {
            if let Some(frame) = self.answers.remove(&number) {
                break frame;
            }
            self.pump()?;
        };
        let headers = frame["headers"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
            .collect();
        let body = frame["body"]
            .as_str()
            .map_or_else(|| Some(Vec::new()), seal::decode)
            .ok_or("a body in base64url")?;
        Ok(Answered {
            status: u16::try_from(frame["status"].as_u64().ok_or("a status")?)?,
            headers,
            body,
        })
    }
}

impl Wire for Tunnel {
    fn ask(
        &mut self,
        method: &str,
        path: &str,
        headers: &[(&str, String)],
        body: &[u8],
    ) -> TestResult<Answered> {
        let number = self.send(method, path, headers, body)?;
        self.answer(number)
    }

    fn listen(&mut self, headers: &[(&str, String)]) -> TestResult<Answered> {
        let number = self.send("GET", "/link/mcp", headers, b"")?;
        self.streaming = Some(number);
        self.events = Events::default();
        self.answer(number)
    }

    fn event(&mut self) -> TestResult<Option<(u64, String)>> {
        loop {
            if let Some(event) = self.events.ready.pop_front() {
                return Ok(event);
            }
            self.pump()?;
        }
    }
}

/// Straight to the address runx serves its link at: each request its own
/// connection, and a stream held on one.
struct Straight {
    address: String,
    cookie: Option<String>,
    stream: Option<BufReader<TcpStream>>,
    events: Events,
}

impl Straight {
    fn new(address: &str) -> Self {
        Self {
            address: address.to_owned(),
            cookie: None,
            stream: None,
            events: Events::default(),
        }
    }

    fn headers<'a>(&self, headers: &[(&'a str, String)]) -> Vec<(&'a str, String)> {
        let mut headers = headers.to_vec();
        if let Some(cookie) = &self.cookie {
            headers.push(("cookie", cookie.clone()));
        }
        headers
    }
}

impl Wire for Straight {
    fn ask(
        &mut self,
        method: &str,
        path: &str,
        headers: &[(&str, String)],
        body: &[u8],
    ) -> TestResult<Answered> {
        http(&self.address, method, path, &self.headers(headers), body)
    }

    fn listen(&mut self, headers: &[(&str, String)]) -> TestResult<Answered> {
        let mut stream = TcpStream::connect(&self.address)?;
        let headers = self.headers(headers);
        stream.write_all(&request(&self.address, "GET", "/link/mcp", &headers, b""))?;
        let mut reader = BufReader::new(stream);
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            if reader.read_line(&mut head)? == 0 {
                break;
            }
        }
        let (status, headers) = read_head(&head)?;
        if !headers
            .get("content-type")
            .is_some_and(|kind| kind.starts_with("text/event-stream"))
        {
            let mut body = Vec::new();
            reader.read_to_end(&mut body)?;
            return Ok(Answered {
                status,
                headers,
                body,
            });
        }
        self.stream = Some(reader);
        self.events = Events::default();
        Ok(Answered {
            status,
            headers,
            body: Vec::new(),
        })
    }

    fn event(&mut self) -> TestResult<Option<(u64, String)>> {
        loop {
            if let Some(event) = self.events.ready.pop_front() {
                return Ok(event);
            }
            let Some(stream) = self.stream.as_mut() else {
                return Ok(None);
            };
            // A chunk's size, then the chunk, until the last, which is empty.
            let mut size = String::new();
            if stream.read_line(&mut size)? == 0 {
                self.stream = None;
                return Ok(None);
            }
            let size = usize::from_str_radix(size.trim(), 16)?;
            let mut chunk = vec![0_u8; size + 2];
            stream.read_exact(&mut chunk)?;
            if size == 0 {
                self.stream = None;
                self.events.ready.push_back(None);
            } else {
                self.events.take(&chunk[..size]);
            }
        }
    }
}

/// A client's key, as the app makes one.
fn client_key() -> TestResult<SigningKey> {
    Ok(SigningKey::from_pkcs8(&SigningKey::generate()?)?)
}

/// What linking gave the client: its home, the id runx named it by, and
/// runx's link key.
struct Paired {
    home: String,
    client: String,
    runx: String,
}

/// The body that links a client with `key` by `code`, proved with `proved`:
/// the code itself, unless the test proves it with something else.
fn pairing(code: &str, key: &SigningKey, proved: &[u8]) -> Vec<u8> {
    let spki = seal::decode(&key.public()).unwrap_or_default();
    let proof = seal::encode(
        ring::hmac::sign(
            &ring::hmac::Key::new(ring::hmac::HMAC_SHA256, proved),
            &spki,
        )
        .as_ref(),
    );
    json!({"code": code_digest(code), "name": "the test", "key": key.public(), "proof": proof})
        .to_string()
        .into_bytes()
}

/// Link the client with `key` by `code`, checking runx's proof that the key
/// it answers with is the key of the runx that printed the code.
fn pair(wire: &mut impl Wire, code: &str, key: &SigningKey) -> TestResult<Paired> {
    let answered = wire.ask(
        "POST",
        "/link/clients",
        &[],
        &pairing(code, key, code.as_bytes()),
    )?;
    assert_eq!(answered.status, 200, "{}", answered.text());
    let paired = answered.json()?;
    let text = |name: &str| -> TestResult<String> {
        Ok(paired[name]
            .as_str()
            .ok_or_else(|| format!("{name}: {paired}"))?
            .to_owned())
    };
    let paired = Paired {
        home: text("home")?,
        client: text("client")?,
        runx: text("runx")?,
    };
    assert_eq!(
        text("proof")?,
        seal::link_proof(
            code,
            &paired.home,
            &paired.client,
            &paired.runx,
            &key.public()
        ),
        "runx proves its key with the code"
    );
    Ok(paired)
}

/// A linked client's session, opened sealed. Its client's other sessions
/// share its way to runx.
struct Session<W: Wire = Tunnel> {
    wire: Rc<RefCell<W>>,
    home: String,
    id: String,
    keys: Keys,
    /// The last number the client sealed with.
    sealed: u64,
    next: u64,
    /// What runx sent the session unasked, opened, not yet looked at.
    unasked: VecDeque<Value>,
}

impl<W: Wire> Session<W> {
    /// Link a new client by `code`, and open its session and its stream.
    fn open(mut wire: W, code: &str) -> TestResult<Self> {
        let key = client_key()?;
        let paired = pair(&mut wire, code, &key)?;
        let mut session = Self::begin(Rc::new(RefCell::new(wire)), &paired, &key)?;
        let listening = session.listen()?;
        assert_eq!(listening.status, 200, "{}", listening.text());
        Ok(session)
    }

    /// Another session of this one's client, the client `paired` with `key`.
    fn another(&self, paired: &Paired, key: &SigningKey) -> TestResult<Self> {
        Self::begin(Rc::clone(&self.wire), paired, key)
    }

    /// Open a session for the client `paired`, with `key`: `initialize`,
    /// signed over the session's point, answered sealed under keys runx's
    /// link key signed for.
    fn begin(wire: Rc<RefCell<W>>, paired: &Paired, key: &SigningKey) -> TestResult<Self> {
        let ours = Ephemeral::new()?;
        let point = ours.point.clone();
        let initialize = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "the test", "version": "0"}}})
        .to_string();
        let time = chrono::Utc::now().to_rfc3339();
        let signature =
            seal::encode(&key.sign(seal::opening_words(&time, &point, &initialize).as_bytes())?);
        let answered = wire.borrow_mut().ask(
            "POST",
            "/link/mcp",
            &[
                ("content-type", "application/json".to_owned()),
                ("runx-home", paired.home.clone()),
                ("runx-client", paired.client.clone()),
                ("runx-time", time),
                ("runx-signature", signature),
                ("runx-seal", point),
            ],
            initialize.as_bytes(),
        )?;
        if answered.status != 200 {
            return Err(format!("{} {}", answered.status, answered.text()).into());
        }
        let header = |name: &str| -> TestResult<String> {
            Ok(answered
                .headers
                .get(name)
                .ok_or_else(|| format!("{name} in {:?}", answered.headers))?
                .clone())
        };
        let (id, theirs) = (header("mcp-session-id")?, header("runx-seal")?);
        let said = seal::transcript(&paired.home, &paired.client, &id, &ours.point, &theirs);
        assert!(
            seal::signed_by(
                &paired.runx,
                said.as_bytes(),
                &header("runx-seal-signature")?
            ),
            "runx signs the session's transcript with its link key"
        );
        let keys = ours.agree(&theirs, &said)?;
        let mut session = Self {
            wire,
            home: paired.home.clone(),
            id,
            keys,
            sealed: 0,
            next: 1,
            unasked: VecDeque::new(),
        };
        let initialized = session.opened(&answered)?;
        assert_eq!(
            initialized["result"]["serverInfo"]["name"], "runx",
            "{initialized}"
        );
        let note =
            session.post(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
        assert_eq!(note.status, 202, "{}", note.text());
        Ok(session)
    }

    /// The headers of a sealed request in this session, under number `seq`.
    fn sealed_headers(&self, seq: u64) -> Vec<(&'static str, String)> {
        vec![
            ("content-type", "text/plain".to_owned()),
            ("runx-home", self.home.clone()),
            ("mcp-session-id", self.id.clone()),
            ("runx-seq", seq.to_string()),
        ]
    }

    /// `message`, sealed under the client's next number: that number, and
    /// the sealed body.
    fn seal(&mut self, method: &str, plain: &[u8]) -> (u64, Vec<u8>) {
        self.sealed += 1;
        let sealed = self.keys.seal(
            Side::App,
            self.sealed,
            &seal::request_words(method, &self.id),
            plain,
        );
        (self.sealed, seal::encode(&sealed).into_bytes())
    }

    /// Post `message`, sealed.
    fn post(&mut self, message: &Value) -> TestResult<Answered> {
        let (seq, body) = self.seal("POST", message.to_string().as_bytes());
        let headers = self.sealed_headers(seq);
        self.ask("POST", &headers, &body)
    }

    /// Ask `/link/mcp` with `method`, `headers` and `body`, as they are.
    fn ask(&self, method: &str, headers: &[(&str, String)], body: &[u8]) -> TestResult<Answered> {
        self.wire
            .borrow_mut()
            .ask(method, "/link/mcp", headers, body)
    }

    /// Open the session's stream, its request sealed.
    fn listen(&mut self) -> TestResult<Answered> {
        let (seq, sealed) = self.seal("GET", b"");
        let mut headers = self.sealed_headers(seq);
        headers.push(("runx-sealed", String::from_utf8(sealed)?));
        self.wire.borrow_mut().listen(&headers)
    }

    /// End the session, its request sealed.
    fn close(&mut self) -> TestResult<Answered> {
        let (seq, sealed) = self.seal("DELETE", b"");
        let mut headers = self.sealed_headers(seq);
        headers.push(("runx-sealed", String::from_utf8(sealed)?));
        self.ask("DELETE", &headers, b"")
    }

    /// runx's sealed answer, opened.
    fn opened(&self, answered: &Answered) -> TestResult<Value> {
        let seq = answered
            .headers
            .get("runx-seq")
            .and_then(|seq| seq.parse().ok())
            .ok_or_else(|| format!("runx-seq: {} {}", answered.status, answered.text()))?;
        let sealed = seal::decode(&answered.text()).ok_or("a sealed answer in base64url")?;
        let plain = self
            .keys
            .open(Side::Runx, seq, &seal::answer_words(&self.id), &sealed)
            .ok_or("runx's answer opens with the session's key")?;
        Ok(serde_json::from_slice(&plain)?)
    }

    /// runx's whole answer to `method` with `params`.
    fn rpc(&mut self, method: &str, params: Value) -> TestResult<Value> {
        let id = self.next;
        self.next += 1;
        let answered =
            self.post(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let answer = self.opened(&answered)?;
        assert_eq!(answer["id"], id, "{answer}");
        Ok(answer)
    }

    /// What runx answers `method` with `params`.
    fn request(&mut self, method: &str, params: Value) -> TestResult<Value> {
        let answer = self.rpc(method, params)?;
        answer
            .get("result")
            .cloned()
            .ok_or_else(|| format!("{method}: {answer}").into())
    }

    /// View `uri`'s first document.
    fn read(&mut self, uri: &str) -> TestResult<Value> {
        let read = self.request("resources/read", json!({"uri": uri}))?;
        Ok(serde_json::from_str(
            read["contents"][0]["text"]
                .as_str()
                .ok_or_else(|| format!("{read}"))?,
        )?)
    }

    /// What tool `name` answers `arguments` with.
    fn call(&mut self, name: &str, arguments: Value) -> TestResult<Value> {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
    }

    /// The next thing runx sends the session unasked, opened: none once its
    /// stream ended.
    fn unasked(&mut self) -> TestResult<Option<Value>> {
        if let Some(said) = self.unasked.pop_front() {
            return Ok(Some(said));
        }
        let event = self.wire.borrow_mut().event()?;
        let Some((seq, data)) = event else {
            return Ok(None);
        };
        let sealed = seal::decode(&data).ok_or("an event in base64url")?;
        let plain = self
            .keys
            .open(Side::Runx, seq, &seal::event_words(&self.id), &sealed)
            .ok_or("runx's event opens with the session's key")?;
        Ok(Some(serde_json::from_slice(&plain)?))
    }

    /// Wait until runx says a view the session watches moved.
    fn moved(&mut self) -> TestResult {
        loop {
            let said = self.unasked()?.ok_or("the session's stream ended")?;
            if said["method"] == "notifications/resources/updated" {
                return Ok(());
            }
        }
    }
}

impl Session<Tunnel> {
    /// Whether runx said a view moved since the stream was last read, every
    /// piece the relay already carried read.
    fn moved_since(&mut self) -> TestResult<bool> {
        loop {
            let Some(event) = self.wire.borrow_mut().events.ready.pop_front() else {
                break;
            };
            if let Some((seq, data)) = event {
                let sealed = seal::decode(&data).ok_or("an event in base64url")?;
                let plain = self
                    .keys
                    .open(Side::Runx, seq, &seal::event_words(&self.id), &sealed)
                    .ok_or("runx's event opens with the session's key")?;
                self.unasked.push_back(serde_json::from_slice(&plain)?);
            }
        }
        let moved = self
            .unasked
            .iter()
            .any(|said| said["method"] == "notifications/resources/updated");
        self.unasked.clear();
        Ok(moved)
    }
}

#[test]
fn a_linked_client_can_wake_a_loop_after_simulation_advances() -> TestResult {
    let root = temp_root("runx-link-sim");
    let _on = AlwaysOn::of(&root);
    fs::create_dir_all(&root)?;
    crate::control::write_ticking_loop(&root)?;
    assert!(runx(&root, &["start", "hourly"]).output()?.status.success());
    let after = chrono::Utc::now().timestamp_millis() + 3_600_000;
    let on = runx(&root, &["on", "--sim", "--not-at-login"]).output()?;
    assert!(
        on.status.success(),
        "{}",
        String::from_utf8_lossy(&on.stderr)
    );
    let exercised = (|| -> TestResult {
        crate::control::watch_sim(&root, |said| {
            said["millis"].as_i64().is_some_and(|at| at >= after)
        })?;
        let (tunnel, code) = linked(&root, &[])?;
        let mut session = Session::open(tunnel, &code)?;
        let loops = session.read("runx://loops")?;
        let workspace = loops["workspace"].as_str().ok_or("a workspace")?;
        let wake = session.call(
            "loop_run_now",
            json!({"workspace": workspace, "loop": "hourly"}),
        )?;
        assert_ne!(wake["isError"], true, "{wake}");
        assert!(wake["structuredContent"]["said"].is_string(), "{wake}");
        Ok(())
    })();
    let off = runx(&root, &["off"]).output()?;
    assert!(off.status.success());
    exercised
}

/// A session its client closes ends at runx: its server goes with what it
/// watched, its stream ends, and a message in it is answered as one in a
/// session runx doesn't know.
#[test]
fn a_session_its_client_closes_ends_at_runx() -> TestResult {
    let root = temp_root("runx-link-close");
    let _on = AlwaysOn::of(&root);
    fs::create_dir_all(&root)?;
    let on = runx(&root, &["on", "--not-at-login"]).output()?;
    assert!(
        on.status.success(),
        "{}",
        String::from_utf8_lossy(&on.stderr)
    );
    let exercised = (|| -> TestResult {
        let (tunnel, code) = linked(&root, &[])?;
        let mut session = Session::open(tunnel, &code)?;
        session.request("resources/subscribe", json!({"uri": "runx://loops"}))?;
        session.request("resources/read", json!({"uri": "runx://loops"}))?;
        let closed = session.close()?;
        assert_eq!(closed.status, 204, "{}", closed.text());
        while session.unasked()?.is_some() {}
        let after = session.post(&json!({"jsonrpc": "2.0", "id": 99, "method": "ping"}))?;
        assert_eq!(after.status, 404, "{}", after.text());
        Ok(())
    })();
    let off = runx(&root, &["off"]).output()?;
    assert!(off.status.success());
    exercised
}

/// A client keeps as many sessions open as runx keeps for one: opening
/// another closes its oldest.
#[test]
fn a_clients_session_past_those_it_keeps_closes_its_oldest() -> TestResult {
    let root = temp_root("runx-link-sessions");
    let _on = AlwaysOn::of(&root);
    fs::create_dir_all(&root)?;
    let on = runx(&root, &["on", "--not-at-login"]).output()?;
    assert!(
        on.status.success(),
        "{}",
        String::from_utf8_lossy(&on.stderr)
    );
    let exercised = (|| -> TestResult {
        let (mut tunnel, code) = linked(&root, &[])?;
        let key = client_key()?;
        let paired = pair(&mut tunnel, &code, &key)?;
        let mut oldest = Session::begin(Rc::new(RefCell::new(tunnel)), &paired, &key)?;
        let mut newer = Vec::new();
        for _ in 2..=8 {
            newer.push(oldest.another(&paired, &key)?);
        }
        oldest.request("ping", json!({}))?;
        newer.push(oldest.another(&paired, &key)?);
        let after = oldest.post(&json!({"jsonrpc": "2.0", "id": 99, "method": "ping"}))?;
        assert_eq!(after.status, 404, "{}", after.text());
        for session in &mut newer {
            session.request("ping", json!({}))?;
        }
        Ok(())
    })();
    let off = runx(&root, &["off"]).output()?;
    assert!(off.status.success());
    exercised
}

#[test]
fn a_linked_clients_sealed_answer_reaches_the_run_and_nothing_else_does() -> TestResult {
    let root = temp_root("runx-link");
    let _on = AlwaysOn::of(&root);
    fs::create_dir_all(&root)?;
    write_asking_loop(&root)?;
    for words in [["start", "asking"], ["run", "asking"]] {
        let done = runx(&root, &words).output()?;
        assert!(
            done.status.success(),
            "{}",
            String::from_utf8_lossy(&done.stderr)
        );
    }
    let exercised = linked(&root, &[]).and_then(|(tunnel, code)| exercise(tunnel, &code, &root));
    let off = runx(&root, &["off"]).output()?;
    assert_eq!(String::from_utf8_lossy(&off.stdout), "runx is off\n");
    exercised
}

fn exercise(mut tunnel: Tunnel, code: &str, root: &Path) -> TestResult {
    let digest = code_digest(code);
    tunnel.told(&digest)?;
    assert!(
        !tunnel.codes.iter().any(|told| told.contains(code)),
        "runx tells the relay only the code's digest"
    );

    // A key proved by another code is refused; one proved by this code is
    // linked, and runx proves its own key with the code in turn.
    let key = client_key()?;
    let refused = tunnel.ask(
        "POST",
        "/link/clients",
        &[],
        &pairing(code, &key, b"not the code"),
    )?;
    assert_eq!(refused.status, 403, "{}", refused.text());
    let paired = pair(&mut tunnel, code, &key)?;

    // A session, sealed, its stream held, watching the day.
    let mut session = Session::begin(Rc::new(RefCell::new(tunnel)), &paired, &key)?;
    assert_eq!(session.listen()?.status, 200);
    session.request("resources/subscribe", json!({"uri": "runx://today"}))?;

    // The day, read until the loop's wake waits on the person.
    let today = loop {
        let today = session.read("runx://today")?;
        if today["tally"]["waiting"] == 1 {
            break today;
        }
        session.moved()?;
    };
    let waiting = &today["waiting"][0];
    let asked = &waiting["requests"][0]["waited"];

    // A message changed on its way is refused: it doesn't open.
    let stop = json!({"jsonrpc": "2.0", "id": 900, "method": "tools/call",
        "params": {"name": "loop_stop", "arguments": {"workspace": waiting["workspace"], "loop": "asking"}}});
    let (seq, mut body) = session.seal("POST", stop.to_string().as_bytes());
    body[3] = if body[3] == b'A' { b'B' } else { b'A' };
    let tampered = session.ask("POST", &session.sealed_headers(seq), &body)?;
    assert_eq!(tampered.status, 400, "{}", tampered.text());
    assert!(tampered.text().contains("link_message_unopened"));

    // A message sent again is refused, though it opens.
    let loops = json!({"jsonrpc": "2.0", "id": 901, "method": "resources/read",
        "params": {"uri": "runx://loops"}});
    let (seq, body) = session.seal("POST", loops.to_string().as_bytes());
    let headers = session.sealed_headers(seq);
    assert_eq!(session.ask("POST", &headers, &body)?.status, 200);
    let again = session.ask("POST", &headers, &body)?;
    assert_eq!(again.status, 409, "{}", again.text());

    // So is one sealed for another session of the same client.
    let mut other = session.another(&paired, &key)?;
    let (seq, body) = other.seal("POST", loops.to_string().as_bytes());
    let mut headers = other.sealed_headers(seq);
    headers.retain(|(name, _)| *name != "mcp-session-id");
    headers.push(("mcp-session-id", session.id.clone()));
    let crossed = session.ask("POST", &headers, &body)?;
    assert_eq!(crossed.status, 400, "{}", crossed.text());
    let loops = session.read("runx://loops")?;
    assert_ne!(
        loops["loops"][0]["state"], "stopped",
        "the stop refused never reached runx: {loops}"
    );

    // The person approves, sealed in their session: the run goes on and
    // writes.
    let approved = session.rpc(
        "tools/call",
        json!({"name": "answer", "arguments": {
            "workspace": waiting["workspace"], "run": waiting["run"],
            "answers": {"approvals": {asked["address"].as_str().ok_or("an address")?: {
                "request_digest": asked["request_digest"], "approved": true, "reason": "write it"}}}}}),
    )?;
    assert!(
        approved.get("error").is_none() && approved["result"]["isError"] != json!(true),
        "{approved}"
    );
    // Told once until it reads, the client reads the day each time it's told.
    while !root.join("told.txt").exists() {
        session.moved()?;
        session.read("runx://today")?;
    }

    // What they decided stays in their day, as they answered it, and the
    // run's own view says what was asked and what they said.
    let now = chrono::Utc::now();
    let day = format!(
        "runx://today?from={}&until={}",
        (now - chrono::Duration::hours(1)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        (now + chrono::Duration::hours(1)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    );
    let run_view = format!(
        "runx://runs/{}/{}",
        waiting["workspace"].as_str().ok_or("a workspace")?,
        waiting["run"].as_str().ok_or("a run")?
    );
    // The run writes its file before it seals: the day, watched, is read
    // again as it changes, until the run the answer took has ended.
    session.request("resources/subscribe", json!({"uri": day}))?;
    let mut today = session.read(&day)?;
    while today["decided"][0]["what"]["after"]["as"] == "running" {
        session.moved()?;
        today = session.read(&day)?;
    }
    let decided = &today["decided"][0]["what"];
    assert_eq!(decided["kind"], "answer", "{today}");
    assert_eq!(decided["said"], "approved", "{today}");
    assert_eq!(
        decided["value"],
        json!({"approved": true, "reason": "write it"})
    );
    assert_eq!(decided["waited"]["request"], asked["request"], "{today}");
    assert_eq!(decided["after"]["as"], "ended", "{today}");
    let run = session.read(&run_view)?;
    assert_eq!(run["answers"][0]["request"], asked["request"], "{run}");
    assert_eq!(
        run["answers"][0]["value"],
        json!({"approved": true, "reason": "write it"})
    );
    Ok(())
}

/// A linked person can submit one run, find it again across a command
/// retry, and see its exact output after answering the run's approval.
#[test]
fn a_linked_person_submits_and_finishes_one_standalone_skill_run() -> TestResult {
    let root = temp_root("runx-link-skill-run");
    let _on = AlwaysOn::of(&root);
    fs::create_dir_all(&root)?;
    write_asking_loop(&root)?;
    assert!(runx(&root, &["start", "asking"]).status()?.success());
    let checked = linked(&root, &[]).and_then(|(tunnel, code)| {
        let mut session = Session::open(tunnel, &code)?;
        let workspace = session.read("runx://loops")?["workspace"].clone();
        let view = session.read("runx://skills")?;
        let asker = view["skills"]
            .as_array()
            .ok_or("skills")?
            .iter()
            .find(|entry| entry["name"] == "asker")
            .ok_or("asker")?;
        assert_eq!(asker["default_method"], "write");
        assert_eq!(asker["methods"][0]["step_outputs"], json!([]));
        let args = json!({"workspace": workspace, "skill": asker["calls"], "method": "write",
            "package_digest": asker["package_digest"],
            "submission": "00000000-0000-4000-8000-000000000001", "inputs": {}});
        let start = session.call("skill_run", args.clone())?;
        let id = start["structuredContent"]["run"]
            .as_str()
            .ok_or_else(|| start.to_string())?;
        let uri = format!(
            "runx://runs/{}/{id}",
            workspace.as_str().ok_or("workspace")?
        );
        let again = session.call("skill_run", args)?;
        assert_eq!(again["structuredContent"]["run"], id, "{again}");
        let pending = (0..100)
            .find_map(|_| {
                let read = session.read(&uri).ok()?;
                if read["run"]["state"] == "paused" {
                    Some(read)
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(25));
                    None
                }
            })
            .ok_or("run never waited for approval")?;
        assert!(!root.join("told.txt").exists());
        let request = &pending["waiting"][0];
        let address = request["address"].as_str().ok_or("approval address")?;
        let approved = session.call(
            "answer",
            json!({
                "workspace": workspace, "run": id, "answers": {"approvals": {
                    (address): {"request_digest": request["request_digest"], "approved": true}
                }}
            }),
        )?;
        assert_ne!(approved["isError"], true, "{approved}");
        let sealed = (0..100)
            .find_map(|_| {
                let read = session.read(&uri).ok()?;
                if read["run"]["state"] == "sealed" {
                    Some(read)
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(25));
                    None
                }
            })
            .ok_or("run never sealed")?;
        assert_eq!(sealed["run"]["outcome"], "completed", "{sealed}");
        assert!(sealed.get("result").is_some(), "{sealed}");
        assert!(sealed.get("wake").is_none(), "{sealed}");
        let settings = session.read("runx://settings")?;
        assert!(!settings.to_string().contains("can't go on"), "{settings}");
        assert_eq!(fs::read_to_string(root.join("told.txt"))?, "told");
        assert_eq!(
            session.read("runx://loops")?["loops"]
                .as_array()
                .ok_or("loops")?
                .len(),
            1
        );
        Ok(())
    });
    assert!(runx(&root, &["off"]).status()?.success());
    checked
}

/// What a linked person meets talking to runx on a model that charges: what
/// they say is taken at once, since no limit meters the conversation, and
/// nothing asks for one. While its turn is at work they're told its run
/// moved as it records each round, not only once it ends; then its reply.
#[test]
fn a_linked_person_talks_on_a_model_that_charges_and_hears_its_turn_at_work() -> TestResult {
    use runx_runtime::scripted_model::{ScriptedModel, complete, drive_env, tool_call};
    use std::sync::{Mutex, mpsc};

    let root = temp_root("runx-link-conversation");
    let _on = AlwaysOn::of(&root);
    // A workspace with no loop of its own yet, and the person's notes.
    fs::create_dir_all(root.join("loops"))?;
    fs::write(
        root.join("notes.md"),
        "The Harbor report is due on 5 December.\n",
    )?;
    // The model reads the notes in each of its first two rounds, and is held
    // at the start of its second and third until the test lets it go: the
    // turn is at work meanwhile, its run open.
    let (asked_send, asked) = mpsc::channel();
    let (release, held) = mpsc::channel::<()>();
    let held = Mutex::new(held);
    let mut rounds = 0;
    let model = ScriptedModel::serve(move |_| {
        rounds += 1;
        if rounds > 1 {
            let _ = asked_send.send(rounds);
            let _ = held.lock().map(|held| held.recv());
        }
        if rounds < 3 {
            tool_call(
                &format!("read-{rounds}"),
                "fs_read",
                &json!({"path": "notes.md"}),
            )
        } else {
            complete(
                "reply",
                &json!({"reply": "The Harbor report is due on 5 December."}),
            )
        }
    })?;
    let env = drive_env(model.endpoint(), "scripted-model");
    // A price is its model's, so the model is the home's before it's priced.
    for (key, value) in [
        ("agent.model", "scripted-model"),
        ("agent.input_price", "0.30"),
        ("agent.output_price", "2.50"),
    ] {
        let set = runx(&root, &["config", "set", key, value])
            .envs(env.iter().cloned())
            .output()?;
        assert!(
            set.status.success(),
            "{}",
            String::from_utf8_lossy(&set.stderr)
        );
    }
    // runx on here serves this workspace.
    assert!(
        runx(&root, &["on"])
            .envs(env.iter().cloned())
            .status()?
            .success()
    );
    let walked = linked(&root, &env).and_then(|(tunnel, code)| {
        let mut session = Session::open(tunnel, &code)?;
        let workspace = session.read("runx://loops")?["workspace"].clone();
        let workspace = workspace.as_str().ok_or("a workspace")?.to_owned();

        // A message said looking at a run is about one of this workspace's
        // runs: another's is refused, never answered here as though it were
        // this one's.
        let elsewhere = session.call("loop_message", json!({"workspace": workspace, "loop": "runx", "text": "Why did this run stop?", "run": "run_of_another_workspace"}))?;
        assert_eq!(elsewhere["isError"], true, "{elsewhere}");
        assert!(elsewhere.to_string().contains("run_of_another_workspace isn't one of this workspace's runs"), "{elsewhere}");

        // What's said is taken at once, with no setup asked of the person:
        // its turn reaches its second round.
        let told = session.call("loop_message", json!({"workspace": workspace, "loop": "runx", "text": "when is the Harbor report due?"}))?;
        assert_ne!(told["isError"], true, "{told}");
        let setup = &told["structuredContent"]["setup"];
        assert!(!setup.as_array().is_some_and(|rows| rows.iter().any(|row| row["kind"] == "model")), "{told}");
        assert_eq!(asked.recv()?, 2);
        let run = session.read("runx://loops")?["conversation"]["live"]["run"].as_str().ok_or("the turn's run")?.to_owned();
        let uri = format!("runx://runs/{workspace}/{run}");
        session.request("resources/subscribe", json!({"uri": uri}))?;

        // Let go of its second round, it reads again and is held in its
        // third, its run open: the person is told it moved, and reads both
        // reads.
        release.send(())?;
        assert_eq!(asked.recv()?, 3);
        session.moved()?;
        let working = session.read(&uri)?;
        assert_ne!(working["run"]["state"], "sealed", "{working}");
        let reads = working["steps"].as_array().into_iter().flatten()
            .flat_map(|step| step["rounds"].as_array().into_iter().flatten())
            .flat_map(|round| round["calls"].as_array().into_iter().flatten())
            .filter(|call| call["target"]["tool"] == "fs.read" && call["ended"].is_string())
            .count();
        assert_eq!(reads, 2, "{working}");

        // Let go, it replies.
        release.send(())?;
        let sealed = loop {
            let view = session.read(&uri)?;
            if view["run"]["state"] == "sealed" {
                break view;
            }
            session.moved()?;
        };
        assert_eq!(sealed["run"]["outcome"], "completed", "{sealed}");
        assert_eq!(sealed["result"]["loop"]["reply"], "The Harbor report is due on 5 December.", "{sealed}");
        Ok(())
    });
    assert!(runx(&root, &["off"]).status()?.success());
    walked
}

/// A message on the always-on (performance.md, journey 10): once its first
/// message has been answered, a message walks no closure, reads, verifies
/// and installs no package, and opens no store. Always-ons in turn serve one workspace: the
/// first makes its conversation, then one answers one message and the next
/// two, each from a start alike, so they differ by a message after the
/// first.
#[test]
fn a_message_after_the_first_walks_no_closure_and_opens_no_store() -> TestResult {
    use runx_runtime::scripted_model::{ScriptedModel, complete, drive_env};

    let root = temp_root("runx-link-message-work");
    let _on = AlwaysOn::of(&root);
    fs::create_dir_all(root.join("loops"))?;
    let model = ScriptedModel::serve(|_| complete("reply", &json!({"reply": "Noted."})))?;
    let env = drive_env(model.endpoint(), "scripted-model");
    let set = runx(&root, &["config", "set", "agent.model", "scripted-model"])
        .envs(env.iter().cloned())
        .output()?;
    assert!(
        set.status.success(),
        "{}",
        String::from_utf8_lossy(&set.stderr)
    );
    answered(&root, &env, 1)?;
    let one = answered(&root, &env, 1)?;
    let two = answered(&root, &env, 2)?;
    for work in [
        "closure_walks",
        "packages_read",
        "package_verifications",
        "package_installs",
        "store_opens",
    ] {
        assert!(one[work].is_u64(), "{work}: {one}");
        assert_eq!(two[work], one[work], "{work}: one message {one}, two {two}");
    }
    Ok(())
}

/// The work counts of an always-on of the workspace at `root`, run with
/// `env`, that answered `messages` messages from a linked person, each said
/// once the one before had its reply.
fn answered(root: &Path, env: &[(String, String)], messages: usize) -> TestResult<Value> {
    let counts = root.join("work-counts.json");
    assert!(
        runx(root, &["on"])
            .envs(env.iter().cloned())
            .env("RUNX_PERF_COUNTS_PATH", &counts)
            .status()?
            .success()
    );
    let walked = linked(root, env).and_then(|(tunnel, code)| {
        let mut session = Session::open(tunnel, &code)?;
        let workspace = session.read("runx://loops")?["workspace"].clone();
        let workspace = workspace.as_str().ok_or("a workspace")?.to_owned();
        // What runx weighs of its bundled skills once a process is weighed
        // by the first read of them: done before the messages, it's alike in
        // each process however long it lives.
        session.read("runx://skills")?;
        session.request("resources/subscribe", json!({"uri": "runx://loops"}))?;
        let mut last = session.read("runx://loops")?["conversation"]["last"]["run"].clone();
        for said in 0..messages {
            let told = session.call(
                "loop_message",
                json!({"workspace": workspace, "loop": "runx", "text": format!("note {said}")}),
            )?;
            assert_ne!(told["isError"], true, "{told}");
            // Its reply is in once the conversation's last run is another,
            // and none of its runs is live. Read again on each telling,
            // whether it came while a read was answered or after.
            last = loop {
                session.moved_since()?;
                let conversation = session.read("runx://loops")?["conversation"].clone();
                if conversation["live"].is_null() && conversation["last"]["run"] != last {
                    assert_eq!(
                        conversation["last"]["ending"]["as"], "answered",
                        "{conversation}"
                    );
                    break conversation["last"]["run"].clone();
                }
                if !session.moved_since()? {
                    session.moved()?;
                }
            };
        }
        Ok(())
    });
    assert!(runx(root, &["off"]).status()?.success());
    walked?;
    Ok(serde_json::from_str(&fs::read_to_string(&counts)?)?)
}

/// A linked person browses the registry runx installs from, installs a skill
/// into a workspace and sees it there, is refused its removal while a loop
/// calls it, and removes it once none does.
/// A browser executor of the test's own on the socket rendezvous runx's
/// executors use (control.md §12): it answers a run's tab as live and
/// records what the host sent it.
struct Executor {
    socket: std::path::PathBuf,
    heard: std::sync::Arc<std::sync::Mutex<Vec<(String, String, Value)>>>,
}

impl Executor {
    fn start() -> TestResult<Self> {
        use std::os::unix::fs::PermissionsExt as _;
        let uid = rustix::process::getuid().as_raw();
        let dir = fs::canonicalize("/tmp")?.join(format!("runx-browser-{uid}"));
        fs::create_dir_all(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        let socket = dir.join(format!("link-test-{}.sock", std::process::id()));
        let _ignored = fs::remove_file(&socket);
        let listener = std::os::unix::net::UnixListener::bind(&socket)?;
        let heard = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let kept = std::sync::Arc::clone(&heard);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ignored = Self::answer(stream, &kept);
            }
        });
        Ok(Self { socket, heard })
    }

    fn answer(
        mut stream: std::os::unix::net::UnixStream,
        heard: &std::sync::Mutex<Vec<(String, String, Value)>>,
    ) -> TestResult {
        let mut read = Vec::new();
        let mut chunk = [0; 4096];
        let (head, body) = loop {
            let count = stream.read(&mut chunk)?;
            read.extend_from_slice(&chunk[..count]);
            if let Some(end) = read.windows(4).position(|window| window == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&read[..end]).into_owned();
                let length: usize = head
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|n| n.trim().to_owned())
                    })
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0);
                while read.len() < end + 4 + length {
                    let count = stream.read(&mut chunk)?;
                    read.extend_from_slice(&chunk[..count]);
                }
                break (head, read[end + 4..end + 4 + length].to_vec());
            }
        };
        let mut line = head.lines().next().unwrap_or_default().split(' ');
        let (method, path) = (
            line.next().unwrap_or_default().to_owned(),
            line.next().unwrap_or_default().to_owned(),
        );
        let answer = if method == "GET" {
            json!({"live": true, "url": "https://example.test/check", "title": "A check",
                "frame": 3, "image": "aGk=", "width": 800, "height": 600})
        } else {
            json!({"ok": true})
        };
        heard.lock().map_err(|_| "poisoned")?.push((
            method,
            path,
            serde_json::from_slice(&body).unwrap_or(Value::Null),
        ));
        let answer = answer.to_string();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
            answer.len()
        )?;
        Ok(())
    }

    fn heard(&self) -> Vec<(String, String, Value)> {
        self.heard
            .lock()
            .map(|heard| heard.clone())
            .unwrap_or_default()
    }
}

impl Drop for Executor {
    fn drop(&mut self) {
        let _ignored = fs::remove_file(&self.socket);
    }
}

#[test]
fn a_linked_person_sees_a_runs_browser_tab_and_works_it() -> TestResult {
    let root = temp_root("runx-link-browser");
    let _on = AlwaysOn::of(&root);
    fs::create_dir_all(&root)?;
    // A started loop makes the workspace one runx serves.
    write_asking_loop(&root)?;
    let started = runx(&root, &["start", "asking"]).output()?;
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    let executor = Executor::start()?;
    let exercised = linked(&root, &[])
        .and_then(|(tunnel, code)| work_the_tab(Session::open(tunnel, &code)?, &executor));
    let off = runx(&root, &["off"]).output()?;
    assert_eq!(String::from_utf8_lossy(&off.stdout), "runx is off\n");
    exercised
}

fn work_the_tab(mut session: Session, executor: &Executor) -> TestResult {
    let loops = session.read("runx://loops")?;
    let workspace = loops["workspace"].as_str().ok_or("a workspace")?.to_owned();
    let view = session.read(&format!("runx://runs/{workspace}/run_a/browser?after=2"))?;
    assert_eq!(
        view,
        json!({"schema": "runx.browser_view.v1", "run": "run_a", "live": true, "tab": {
            "url": "https://example.test/check", "title": "A check", "frame": 3,
            "image": "aGk=", "width": 800.0, "height": 600.0}}),
    );
    let event = json!({"type": "down", "x": 0.25, "y": 0.5});
    let done = session.call(
        "browser_input",
        json!({"workspace": workspace, "run": "run_a", "event": event}),
    )?;
    assert_ne!(done["isError"], true, "{done}");
    assert_eq!(
        done["structuredContent"]["said"], "worked the browser of run run_a",
        "{done}"
    );
    session.read(&format!("runx://runs/{workspace}/run_b/browser"))?;

    // The host found the run's tab by its scope, gave the person's input to
    // that tab exactly, and another run is another tab.
    let heard = executor.heard();
    let scope_of = |path: &str| {
        path.trim_start_matches("/view/")
            .split(['/', '?'])
            .next()
            .unwrap_or_default()
            .to_owned()
    };
    assert_eq!(heard.len(), 3, "{heard:?}");
    let scope = scope_of(&heard[0].1);
    assert!(
        scope.len() == 64 && scope.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "{scope}"
    );
    assert_eq!(heard[0].0, "GET");
    assert!(
        heard[0].1.ends_with("?after=2&wait=45000"),
        "{}",
        heard[0].1
    );
    assert_eq!(
        heard[1],
        ("POST".to_owned(), format!("/view/{scope}/input"), event)
    );
    assert_ne!(scope_of(&heard[2].1), scope);
    Ok(())
}

#[test]
fn a_linked_person_installs_and_removes_a_registry_skill() -> TestResult {
    let root = temp_root("runx-link-registry");
    let _on = AlwaysOn::of(&root);
    fs::create_dir_all(&root)?;
    // A started loop makes the workspace one runx serves.
    write_asking_loop(&root)?;
    let started = runx(&root, &["start", "asking"]).output()?;
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    let registry = LoopbackRegistry::serve()?;
    registry.publish(Publication::new(
        "acme",
        "1.0.0",
        include_str!("../../../fixtures/registry/install/echo/SKILL.md"),
        Some(include_str!(
            "../../../fixtures/registry/install/echo/run.yaml"
        )),
    ))?;
    let mut env = registry.env()?;
    env.insert("RUNX_REGISTRY_URL".to_owned(), registry.url.clone());
    let exercised = linked(&root, &env.into_iter().collect::<Vec<_>>())
        .and_then(|(tunnel, code)| install_and_remove(Session::open(tunnel, &code)?, &root));
    let off = runx(&root, &["off"]).output()?;
    assert_eq!(String::from_utf8_lossy(&off.stdout), "runx is off\n");
    exercised
}

fn install_and_remove(mut session: Session, root: &Path) -> TestResult {
    let loops = session.read("runx://loops")?;
    let workspace = loops["workspace"].as_str().ok_or("a workspace")?.to_owned();

    // A refusal names the field of the person's form it's about.
    let refused = session.call(
        "loop_new",
        json!({"workspace": workspace, "loop": "echoing", "calls": "acme/echo#default",
            "brief": "Echo.", "on": [{"every": "1d"}, {"every": "soon"}]}),
    )?;
    assert_eq!(refused["isError"], true, "{refused}");
    assert_eq!(refused["structuredContent"]["field"], "/on/1", "{refused}");

    // The registry, as a person browses it: each skill's card, and nowhere
    // installed yet.
    let found = session.read("runx://registry?q=echo")?;
    let echo = &found["skills"][0];
    assert_eq!(echo["package"], "acme/echo", "{found}");
    assert_eq!(echo["publisher"]["slug"], "acme", "{found}");
    assert_eq!(echo["tier"], "community", "{found}");
    assert_eq!(echo["maturity"], "alpha", "{found}");
    assert_eq!(echo["version"], "1.0.0", "{found}");
    assert!(
        echo["mark_url"]
            .as_str()
            .is_some_and(|url| url.starts_with("http://127.0.0.1")),
        "{found}"
    );
    assert!(echo.get("installed").is_none(), "{found}");

    // Installed, verified as it's written, and shown where it is.
    let installed = session.call(
        "skill_install",
        json!({"workspace": workspace, "skill": "acme/echo"}),
    )?;
    assert_eq!(
        installed["structuredContent"]["said"],
        "installed acme/echo 1.0.0, which the registry vouches for as community",
        "{installed}"
    );
    let found = session.read("runx://registry?q=echo")?;
    assert_eq!(
        found["skills"][0]["installed"],
        json!([{"workspace": workspace, "version": "1.0.0"}]),
        "{found}"
    );

    // A loop calls it, so it stays.
    fs::write(
        root.join("loops/echoing.yaml"),
        "calls: acme/echo#default\nbrief: Echo.\non: [{every: 1d}]\n",
    )?;
    let refused = session.call(
        "skill_remove",
        json!({"workspace": workspace, "skill": "acme/echo"}),
    )?;
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(refused.to_string().contains("echoing"), "{refused}");

    // Once the person removes that loop, nothing calls it, and it goes.
    // The removal holds whatever the server notes of the person's edit
    // meanwhile, so one is enough.
    let unlooped = session.call(
        "loop_remove",
        json!({"workspace": workspace, "loop": "echoing"}),
    )?;
    assert_ne!(unlooped["isError"], true, "{unlooped}");
    let removed = session.call(
        "skill_remove",
        json!({"workspace": workspace, "skill": "acme/echo"}),
    )?;
    assert_eq!(
        removed["structuredContent"]["said"], "removed acme/echo 1.0.0",
        "{removed}"
    );
    assert!(!crate::support::added_skills().join("acme/echo").exists());
    let found = session.read("runx://registry?q=echo")?;
    assert!(found["skills"][0].get("installed").is_none(), "{found}");

    // What the person saw, across every workspace, says where each store
    // stands after it, so a client knows which views to read again; each
    // store by its key, which says nothing of where it lies.
    let seen = session.call("seen", json!({"through": "2026-11-20T00:00:00Z"}))?;
    assert!(
        seen["structuredContent"]["at"]
            .as_object()
            .is_some_and(|at| !at.is_empty() && at.keys().all(|key| key.starts_with("sha256:"))),
        "{seen}"
    );
    Ok(())
}

/// A loop and a standalone run in different workspaces share the host's
/// slots. Hold both while a linked person submits and retries 56 runs.
#[test]
#[allow(
    clippy::print_stderr,
    reason = "report the focused qualification counters"
)]
fn always_on_recovers_a_saturated_run_backlog() -> TestResult {
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::{Duration, Instant};

    use runx_contracts::{RunEventFact, RunOutcome, RunState};
    use runx_runtime::run_record::RunFilter;
    use runx_runtime::scripted_model::{complete, drive_env, write_chat_response};

    const BACKLOG: usize = 56;
    let temp = tempfile::tempdir()?;
    let root = &temp.path().join("standalone");
    let loop_root = &temp.path().join("scheduled");
    let skill = root.join("skills/backlog");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: backlog\ndescription: Confirms a ticket.\n---\n\n## Agent task: confirm\n\nReturn the ticket unchanged.\n",
    )?;
    fs::write(
        skill.join("run.yaml"),
        r#"minimum_runx: 0.12.0
methods:
  confirm:
    inputs: {ticket: {type: string}}
    steps:
      - id: confirm
        agent: confirm
        inputs: {ticket: $input.ticket}
        outputs: {ticket: {type: string}}
"#,
    )?;
    let loop_skill = loop_root.join("skills/backlog");
    fs::create_dir_all(&loop_skill)?;
    fs::copy(skill.join("SKILL.md"), loop_skill.join("SKILL.md"))?;
    fs::copy(skill.join("run.yaml"), loop_skill.join("run.yaml"))?;
    fs::create_dir(loop_root.join("loops"))?;
    fs::write(
        loop_root.join("loops/backlog.yaml"),
        "calls: ./skills/backlog#confirm\nbrief: Confirm the ticket.\ninputs: {ticket: hold-loop}\non: [{every: 1d}]\n",
    )?;
    for words in [["start", "backlog"], ["run", "backlog"]] {
        let done = runx(loop_root, &words)
            .env("RUNX_HOME", root.join("home"))
            .env("RUNX_PROJECT_DIR", loop_root.join(".runx"))
            .output()?;
        assert!(
            done.status.success(),
            "{}",
            String::from_utf8_lossy(&done.stderr)
        );
    }

    let model = TcpListener::bind("127.0.0.1:0")?;
    model.set_nonblocking(true)?;
    let mut config = drive_env(
        &format!("http://{}/v1/chat/completions", model.local_addr()?),
        "backlog-test",
    );
    config.push(("RUNX_MAX_ACTIVE_RUNS".into(), "2".into()));
    let env = BTreeMap::from([
        ("RUNX_HOME".into(), root.join("home").display().to_string()),
        (
            "RUNX_PROJECT_DIR".into(),
            crate::support::project_dir().display().to_string(),
        ),
    ]);
    let mut loop_env = env.clone();
    loop_env.insert(
        "RUNX_PROJECT_DIR".into(),
        loop_root.join(".runx").display().to_string(),
    );
    let filter = RunFilter {
        limit: Some(BACKLOG + 3),
        ..Default::default()
    };

    let mut host = BacklogHost::start(root, &config)?;
    let (ticket, held_loop) = backlog_request(&model)?;
    assert_eq!(ticket, "hold-loop");
    let (tunnel, code) = linked(root, &config)?;
    let mut session = Session::open(tunnel, &code)?;
    let views = session.request("resources/read", json!({"uri": "runx://loops"}))?;
    let views: Vec<runx_contracts::views::LoopsView> = views["contents"]
        .as_array()
        .ok_or("loop views")?
        .iter()
        .map(|view| serde_json::from_str(view["text"].as_str().unwrap_or_default()))
        .collect::<Result<_, _>>()?;
    assert_eq!(views.len(), 2);
    let workspace = &views
        .iter()
        .find(|view| view.loops.is_empty())
        .ok_or("standalone workspace")?
        .workspace;
    let loaded = runx_runtime::load_validated_skill_package(&skill)?;
    let loop_workspace = &views
        .iter()
        .find(|view| !view.loops.is_empty())
        .ok_or("loop workspace")?
        .workspace;
    let submit = |session: &mut Session,
                  workspace: &str,
                  number: usize,
                  ticket: &str|
     -> TestResult<String> {
        let submission = format!("00000000-0000-4000-8000-{number:012}");
        let result = session.call(
            "skill_run",
            json!({
                "workspace": workspace, "skill": "./skills/backlog", "method": "confirm",
                "package_digest": loaded.package.package_digest,
                "submission": submission, "inputs": {"ticket": ticket}
            }),
        )?;
        let id = format!("run_ui_{submission}");
        assert_eq!(result["structuredContent"]["run"], id, "{result}");
        Ok(id)
    };
    let interrupted = submit(&mut session, workspace, 0, "hold-run")?;
    let (ticket, held_run) = backlog_request(&model)?;
    assert_eq!(ticket, "hold-run");
    let mut accepted = BTreeMap::new();
    for number in 1..=BACKLOG {
        let ticket = format!("ticket-{number}");
        let id = submit(&mut session, workspace, number, &ticket)?;
        if number == 1 || number == BACKLOG {
            assert_eq!(submit(&mut session, workspace, number, &ticket)?, id);
        }
        accepted.insert(id, ticket);
    }

    let neighbor = submit(&mut session, loop_workspace, BACKLOG + 2, "neighbor")?;
    // Accepted while every slot is taken: nothing drives it yet.
    assert_eq!(
        runx_runtime::KernelStore::for_project(&runx_runtime::RunxPaths::resolve(
            &loop_env, loop_root
        ))?
        .read(|read| runx_runtime::run_record::read_run(
            read, &loop_env, loop_root, &neighbor, None
        ))?
        .run
        .state,
        RunState::Stopped
    );

    let queued =
        runx_runtime::KernelStore::for_project(&runx_runtime::RunxPaths::resolve(&env, root))?
            .read(|read| runx_runtime::run_record::list_runs(read, &env, root, &filter))?;
    let interrupted_loop = runx_runtime::KernelStore::for_project(
        &runx_runtime::RunxPaths::resolve(&loop_env, loop_root),
    )?
    .read(|read| runx_runtime::run_record::list_runs(read, &loop_env, loop_root, &filter))?
    .runs
    .into_iter()
    .find(|run| run.run_id.as_str() != neighbor)
    .ok_or("no live loop run")?
    .run_id
    .to_string();
    for run in queued
        .runs
        .iter()
        .filter(|run| accepted.contains_key(run.run_id.as_str()))
    {
        assert_eq!(run.state, RunState::Stopped);
    }
    assert_eq!(
        queued
            .runs
            .iter()
            .filter(|run| accepted.contains_key(run.run_id.as_str()))
            .count(),
        BACKLOG
    );
    let before = Instant::now();
    assert!(session.read("runx://loops")?["workspace"].is_string());
    assert!(matches!(model.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock));
    let saturated_read = before.elapsed();

    // Persist a managed turn without a configured model. Recovery must also
    // find this run, which is paused without an answer, after restart.
    let parked = "run_ui_00000000-0000-4000-8000-000000000057";
    let parked_run = unsigned_runx_command_at(root)
        .envs(&env)
        .args([
            "skill",
            "./skills/backlog#confirm",
            "--drive",
            "--run-id",
            parked,
            "-i",
            "ticket=parked",
            "--json",
        ])
        .output()?;
    let paused =
        runx_runtime::KernelStore::for_project(&runx_runtime::RunxPaths::resolve(&env, root))?
            .read(|read| runx_runtime::run_record::read_run(read, &env, root, parked, None))
            .map_err(|why| format!("{why}: {}", String::from_utf8_lossy(&parked_run.stderr)))?;
    assert_eq!(paused.run.state, RunState::Paused);
    assert_eq!(paused.run.driver, runx_contracts::RunDriver::Managed);
    assert!(
        matches!(paused.waiting.as_slice(), [waited] if matches!(waited.request, runx_contracts::ResolutionRequest::Turn { .. }))
    );

    // Kill the real daemon with both slots occupied and all submissions durable.
    host.0.kill()?;
    host.0.wait()?;
    drop((held_loop, held_run, session));
    let restarted = Instant::now();
    let _host = BacklogHost::start(root, &config)?;
    accepted.insert(interrupted, "hold-run".into());
    accepted.insert(interrupted_loop.clone(), "hold-loop".into());
    accepted.insert(parked.into(), "parked".into());
    accepted.insert(neighbor.clone(), "neighbor".into());
    let mut pending: BTreeSet<_> = accepted.values().cloned().collect();
    let mut neighbor_position = 0;
    while !pending.is_empty() {
        let (ticket, mut stream) = backlog_request(&model)?;
        if ticket == "neighbor" {
            neighbor_position = accepted.len() - pending.len() + 1;
        }
        assert!(
            pending.remove(&ticket),
            "unexpected or duplicate model work for {ticket}"
        );
        write_chat_response(
            &mut stream,
            &complete("confirm", &json!({"ticket": ticket})),
        )?;
    }
    assert!(
        (1..=4).contains(&neighbor_position),
        "the other workspace's queued run started in position {neighbor_position}"
    );
    loop {
        let finished =
            runx_runtime::KernelStore::for_project(&runx_runtime::RunxPaths::resolve(&env, root))?
                .read(|read| runx_runtime::run_record::list_runs(read, &env, root, &filter))?
                .runs
                .into_iter()
                .chain(
                    runx_runtime::KernelStore::for_project(&runx_runtime::RunxPaths::resolve(
                        &loop_env, loop_root,
                    ))?
                    .read(|read| {
                        runx_runtime::run_record::list_runs(read, &loop_env, loop_root, &filter)
                    })?
                    .runs,
                )
                .filter(|run| {
                    accepted.contains_key(run.run_id.as_str())
                        && run.outcome == Some(RunOutcome::Completed)
                })
                .count();
        // Each run seals after its model's answer: read again until all
        // have, however long a loaded machine takes.
        if finished == accepted.len() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut receipts = BTreeSet::new();
    for (id, ticket) in accepted {
        let (env, root) = if id == interrupted_loop || id == neighbor {
            (&loop_env, loop_root)
        } else {
            (&env, root)
        };
        let read =
            runx_runtime::KernelStore::for_project(&runx_runtime::RunxPaths::resolve(env, root))?
                .read(|read| runx_runtime::run_record::read_run(read, env, root, &id, None))?;
        assert!(!read.more);
        let steps: Vec<_> = read
            .events
            .iter()
            .filter_map(|event| match &event.event {
                RunEventFact::Step {
                    step_id,
                    succeeded: true,
                    output,
                    ..
                } if step_id.as_str() == "confirm" => Some(
                    output
                        .get("ticket")
                        .and_then(runx_contracts::JsonValue::as_str),
                ),
                _ => None,
            })
            .collect();
        assert_eq!(steps, [Some(ticket.as_str())], "{id}");
        assert_eq!(
            read.events
                .iter()
                .filter(|event| matches!(event.event, RunEventFact::Sealed { .. }))
                .count(),
            1,
            "{id}"
        );
        assert!(receipts.insert(read.run.receipt_id.ok_or("sealed receipt")?));
    }
    assert!(matches!(model.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock));
    eprintln!(
        "workspaces=2 active_limit=2 held_loop=1 held_standalone=1 queued={} neighbor_dispatch={neighbor_position} duplicate_submissions=2 interrupted_recovered=2 parked_turn_recovered=1 completed={} unique_receipts={} saturated_read_ms={:.2} restart_to_verified_ms={:.2}",
        BACKLOG + 1,
        receipts.len(),
        receipts.len(),
        saturated_read.as_secs_f64() * 1000.0,
        restarted.elapsed().as_secs_f64() * 1000.0
    );
    Ok(())
}

/// Own the real foreground daemon so a failed check never leaves it running.
struct BacklogHost(std::process::Child);

impl BacklogHost {
    fn start(root: &Path, config: &[(String, String)]) -> TestResult<Self> {
        Ok(Self(
            runx(root, &["on", "--foreground"])
                .envs(config.iter().cloned())
                .spawn()?,
        ))
    }
}

impl Drop for BacklogHost {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The next model request, waited on however long runx takes to make it,
/// kept open so the caller decides when its slot is released. The listener
/// stays non-blocking between requests, so the test can see that none
/// arrived while both slots are held.
fn backlog_request(listener: &TcpListener) -> TestResult<(String, TcpStream)> {
    listener.set_nonblocking(false)?;
    let accepted = listener.accept();
    listener.set_nonblocking(true)?;
    let (mut stream, _) = accepted?;
    stream.set_nonblocking(false)?;
    let request = runx_runtime::scripted_model::read_chat_request(&mut stream)?;
    let context = runx_runtime::scripted_model::run_context(&request).ok_or("no run context")?;
    let ticket = context["inputs"]["ticket"].as_str().ok_or("no ticket")?;
    Ok((ticket.to_owned(), stream))
}

/// One request to a served link, read whole.
fn http(
    address: &str,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: &[u8],
) -> TestResult<Answered> {
    let mut stream = TcpStream::connect(address)?;
    stream.write_all(&request(address, method, path, headers, body))?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer)?;
    let cut = answer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or("an answer's head")?;
    let (status, headers) = read_head(&String::from_utf8_lossy(&answer[..cut]))?;
    Ok(Answered {
        status,
        headers,
        body: answer[cut + 4..].to_vec(),
    })
}

/// An answer's head: its status, and its headers by lowercase name.
fn read_head(head: &str) -> TestResult<(u16, BTreeMap<String, String>)> {
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .ok_or("a status")?
        .parse()?;
    let headers = lines
        .filter_map(|line| line.split_once(": "))
        .map(|(name, value)| (name.to_ascii_lowercase(), value.to_owned()))
        .collect();
    Ok((status, headers))
}

fn request(
    address: &str,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: &[u8],
) -> Vec<u8> {
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    [request.into_bytes(), body.to_vec()].concat()
}

#[cfg(unix)]
#[test]
fn service_commands_reconcile_the_record_with_the_lock() -> TestResult {
    let root = tempfile::tempdir()?;
    let root = root.path();
    let dir = root.join("home/always-on");
    fs::create_dir_all(&dir)?;
    // A known live PID with no service token cannot confirm shutdown.
    fs::write(
        dir.join("state.json"),
        json!({"pid":std::process::id(),"port":0,"started_at":"test"}).to_string(),
    )?;
    let lock = dir.join("lock");
    assert!(!runx(root, &["off"]).output()?.status.success());
    fs::write(&lock, b"")?;
    assert!(!runx(root, &["off"]).output()?.status.success());
    assert!(!runx(root, &["on"]).output()?.status.success());
    fs::remove_file(&lock)?;
    fs::create_dir(&lock)?;
    let unknown = runx(root, &["status"]).output()?;
    assert!(!unknown.status.success());
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("checking the service lock"));
    fs::remove_file(dir.join("state.json"))?;
    let failed = runx(root, &["on"]).output()?;
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("checking the service lock"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn served_sign_in_enforces_grants_on_the_live_control_session() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    let root = tempfile::tempdir()?;
    let root = root.path();
    let address = TcpListener::bind("127.0.0.1:0")?.local_addr()?.to_string();
    let config = root.join("identity.json");
    let home = root.join("home");
    fs::create_dir(&home)?;
    let issuer = "https://sso.example.test";
    let origin = "https://runx.example.test";
    let put_private = |file: &Path, value: &Value| -> TestResult {
        let replacement = file.with_extension("new");
        fs::write(&replacement, value.to_string())?;
        fs::set_permissions(&replacement, fs::Permissions::from_mode(0o600))?;
        fs::rename(replacement, file)?;
        Ok(())
    };
    put_private(
        &config,
        &json!({"issuer": issuer, "public_origin": origin, "client_id": "runx", "label": "Company"}),
    )?;
    let workspace = runx_runtime::WorkspaceEnv::from_admitted(BTreeMap::from([
        ("RUNX_HOME".to_owned(), home.display().to_string()),
        ("RUNX_CWD".to_owned(), root.display().to_string()),
    ]))?;
    runx_runtime::link::issue_code(
        &workspace,
        Some(&runx_runtime::link::Through::Serve(address.clone())),
        || Ok(()),
        || Ok(None),
    )?;
    let link: Value = serde_json::from_slice(&fs::read(home.join("link.json"))?)?;
    let binding =
        code_digest(&json!([link["home"], issuer, origin, "runx", null, null, []]).to_string());
    // Start at the persisted session boundary. The signed provider exchange
    // is covered separately by the runtime's issuer fixtures.
    let now = chrono::Utc::now().timestamp();
    let saved_login = |subject: &str, authenticated: i64| {
        json!({
            "binding": binding, "flow":code_digest("test_binding"), "subject": subject, "authenticated": authenticated,
            "expires": now + 600, "staff_claim": false, "admin_claim": true, "client": null
        })
    };
    put_private(
        &home.join("browser-sessions.json"),
        &json!({
            code_digest("browser_staff"): saved_login("staff", now),
            code_digest("browser_admin"): saved_login("admin", now),
            code_digest("browser_stale"): saved_login("stale", now - 301),
        }),
    )?;
    let access = home.join("browser-access.json");
    let put_access = |revoked: &[&str]| {
        put_private(
            &access,
            &json!({"issuer": issuer, "staff": ["staff", "admin", "stale"], "superadmins": ["admin", "stale"], "revoked": revoked}),
        )
    };
    put_access(&[])?;
    let registry = TcpListener::bind("127.0.0.1:0")?;
    registry.set_nonblocking(true)?;
    let mut on = BacklogHost(
        runx(root, &["on", "--foreground"])
            .env(
                "RUNX_REGISTRY_URL",
                format!("http://{}", registry.local_addr()?),
            )
            .env("RUNX_PUBLIC_API_ALLOW_PRIVATE_NETWORK", "1")
            .env("RUNX_BROWSER_SIGN_IN", &config)
            .stdout(std::process::Stdio::piped())
            .spawn()?,
    );
    let lines = BufReader::new(on.0.stdout.take().ok_or("runx log")?).lines();
    let mut ready = false;
    for line in lines {
        if line?.ends_with(&format!("serving its link at {address}")) {
            ready = true;
            break;
        }
    }
    assert!(ready, "runx serves its link");

    // Deny the retirement write. The command must tell the operator why
    // the live service could not be stopped and remain usable afterward.
    let blocked = home.join("always-on/state.tmp");
    fs::create_dir(&blocked)?;
    let rejected = runx(root, &["off"]).output()?;
    fs::remove_dir(&blocked)?;
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("state.tmp"));

    // Both Settings and the browser handler must keep the same startup
    // policy even if its backing file is removed before a service restart.
    fs::remove_file(&config)?;

    // An unconfigured shell may neither switch this service to a relay
    // nor provision a legacy pairing code in its managed home.
    for args in [
        vec!["link", "http://127.0.0.1:9"],
        vec!["link", "--serve", &address],
    ] {
        let refused = runx(root, &args)
            .env_remove("RUNX_BROWSER_SIGN_IN")
            .output()?;
        assert!(!refused.status.success());
        assert!(String::from_utf8_lossy(&refused.stderr).contains("browser sign-in configuration"));
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(home.join("link.json"))?)?,
            link
        );
        assert!(home.join("browser-sessions.json").is_file());
    }

    let mut browser = Straight::new(&address);
    assert_eq!(
        browser.ask("POST", "/link/clients", &[], b"{}")?.status,
        401
    );
    assert_eq!(
        browser.ask("GET", "/link/sign-in/admin", &[], b"")?.status,
        401
    );
    browser.cookie =
        Some("__Host-runx_oidc=test_binding; __Host-runx_login=browser_stale".to_owned());
    assert_eq!(
        browser.ask("GET", "/link/sign-in/admin", &[], b"")?.status,
        403
    );
    browser.cookie =
        Some("__Host-runx_oidc=test_binding; __Host-runx_login=browser_admin".to_owned());
    let challenge = seal::encode(&[7; 32]);
    let admin = format!("/link/sign-in/admin?challenge={challenge}");
    let proof = browser.ask("GET", &admin, &[], b"")?;
    assert_eq!(proof.status, 200, "{}", proof.text());
    let signed = proof.json()?;
    let mut body = signed["proof"].clone();
    assert_eq!(body["scope"], "runx.browser.superadmin");
    assert_eq!(body["home"], link["home"]);
    assert_eq!(body["origin"], origin);
    assert_eq!(body["challenge"], challenge);
    let home_key = SigningKey::from_pkcs8(link["key"].as_str().ok_or("home key")?)?.public();
    let signature = signed["signature"].as_str().ok_or("superadmin signature")?;
    assert!(seal::signed_by(
        &home_key,
        &runx_contracts::to_canonical_bytes(&body)?,
        signature
    ));
    body["home"] = json!("another-home");
    assert!(!seal::signed_by(
        &home_key,
        &runx_contracts::to_canonical_bytes(&body)?,
        signature
    ));
    assert_eq!(
        proof.headers.get("cache-control").map(String::as_str),
        Some("no-store")
    );
    browser.cookie =
        Some("__Host-runx_oidc=test_binding; __Host-runx_login=browser_staff".to_owned());
    assert_eq!(
        browser.ask("GET", "/link/sign-in/admin", &[], b"")?.status,
        403
    );
    assert_eq!(
        browser
            .ask("GET", "/link/sign-in/admin/start", &[], b"")?
            .status,
        403
    );
    let key = client_key()?;
    let mode = browser.ask("GET", "/link/sign-in", &[], b"")?.json()?;
    let challenge = mode["challenge"].as_str().ok_or("challenge")?;
    let proof = seal::encode(&key.sign(format!("runx.browser.enroll\n{challenge}").as_bytes())?);
    let enrolled = browser.ask(
        "POST",
        "/link/sign-in/client",
        &[("origin", origin.to_owned())],
        json!({"key": key.public(), "proof":proof,"previous": null})
            .to_string()
            .as_bytes(),
    )?;
    assert_eq!(enrolled.status, 200, "{}", enrolled.text());
    let enrolled = enrolled.json()?;
    let field = |name: &str| -> TestResult<String> {
        Ok(enrolled[name]
            .as_str()
            .ok_or_else(|| format!("missing {name}"))?
            .to_owned())
    };
    let paired = Paired {
        home: field("home")?,
        client: field("client")?,
        runx: field("runx")?,
    };
    // Loss of authority can close an in-flight transport session. The
    // browser checks access again before establishing a new session.
    fs::write(&access, b"{")?;
    let uncertain = browser.ask("POST", "/link/mcp", &[], b"{}")?;
    assert_eq!(uncertain.status, 503);
    assert_eq!(uncertain.json()?["code"], "link_sign_in_unavailable");
    assert_eq!(browser.ask("GET", "/link/sign-in", &[], b"")?.status, 503);
    put_access(&[])?;
    let wire = Rc::new(RefCell::new(browser));
    let mut session = Session::begin(Rc::clone(&wire), &paired, &key)?;
    let settings = session.read("runx://settings")?;
    assert_eq!(settings["link"]["served"], address);
    assert_eq!(settings["clients"][0]["id"], paired.client);
    assert_eq!(session.listen()?.status, 200);
    wire.borrow_mut().cookie = None;
    assert_eq!(
        session
            .post(&json!({"id": 50, "jsonrpc": "2.0", "method": "ping"}))?
            .status,
        401
    );
    wire.borrow_mut().cookie =
        Some("__Host-runx_oidc=test_binding; __Host-runx_login=browser_staff".to_owned());
    // A registry read has reached the real control server when its request
    // reaches this listener. Revoke the requester before releasing the reply.
    let held = json!({"id": 52, "jsonrpc": "2.0", "method": "resources/read",
        "params": {"uri": "runx://registry?q=held"}});
    let (seq, body) = session.seal("POST", held.to_string().as_bytes());
    let headers = session.sealed_headers(seq);
    let mut reader = Straight::new(&address);
    reader.cookie.clone_from(&wire.borrow().cookie);
    let request = std::thread::spawn(move || {
        reader
            .ask("POST", "/link/mcp", &headers, &body)
            .map_err(|e| e.to_string())
    });
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut stream = loop {
        match registry.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if request.is_finished() {
                    let reply = request.join().map_err(|_| "early response")??;
                    return Err(format!(
                        "the held read returned early: {}",
                        session.opened(&reply)?
                    )
                    .into());
                }
                if std::time::Instant::now() >= until {
                    return Err("the held read never reached the registry".into());
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => return Err(error.into()),
        }
    };
    // A socket accepted from a nonblocking listener inherits that mode on macOS.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line)?;
    assert!(line.starts_with("GET "), "{line}");
    put_access(&["staff", "admin"])?;
    stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: 2\r\n\r\n{}")?;
    drop(stream);
    assert_eq!(request.join().map_err(|_| "held request")??.status, 401);
    assert!(
        registry.accept().is_err(),
        "the withdrawn read was replayed"
    );
    assert_eq!(
        session
            .post(&json!({"id": 51, "jsonrpc": "2.0", "method": "ping"}))?
            .status,
        401
    );
    assert!(session.unasked()?.is_none(), "revoked event stream closes");
    wire.borrow_mut().cookie =
        Some("__Host-runx_oidc=test_binding; __Host-runx_login=browser_admin".to_owned());
    assert_eq!(
        wire.borrow_mut()
            .ask("GET", "/link/sign-in/admin", &[], b"")?
            .status,
        401
    );
    assert!(runx(root, &["off"]).status()?.success());
    assert!(on.0.try_wait()?.is_some());
    Ok(())
}

/// A browser links to the runx that serves its link, with nothing between
/// them: it pairs by the code runx printed and checks runx's proof, opens a
/// sealed session and reads a view that says the link is served, is refused
/// a message it sent before, holds the session's stream until it ends the
/// session, and keeps its notification choices, in the session, with runx's
/// own push key. A client that isn't the one linked opens no session.
#[test]
fn a_browser_links_to_and_talks_with_the_runx_that_serves_its_link() -> TestResult {
    let root = temp_root("runx-served-link");
    fs::create_dir_all(&root)?;
    let _off = AlwaysOn::of(&root);
    let mut on = runx(&root, &["on", "--foreground"])
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    let mut said = BufReader::new(on.stdout.take().ok_or("its log")?).lines();
    let mut until = |wanted: &dyn Fn(&str) -> bool| -> TestResult {
        loop {
            let line = said.next().ok_or("runx ended before it said so")??;
            if wanted(&line) {
                return Ok(());
            }
        }
    };
    until(&|line| line.contains(", port "))?;
    let address = format!(
        "127.0.0.1:{}",
        TcpListener::bind("127.0.0.1:0")?.local_addr()?.port()
    );
    let linked = runx(&root, &["link", "--serve", &address]).output()?;
    assert!(
        linked.status.success(),
        "{}",
        String::from_utf8_lossy(&linked.stderr)
    );
    let printed = String::from_utf8(linked.stdout)?;
    assert!(
        printed.contains(&format!("served at {address}")),
        "{printed}"
    );
    let code = printed
        .split_whitespace()
        .nth(1)
        .ok_or("a code")?
        .replace('-', "");
    until(&|line| line.ends_with(&format!("serving its link at {address}")))?;
    // A probe's HEAD is answered as its GET is, with no body.
    let probed = http(&address, "HEAD", "/health", &[], b"")?;
    assert_eq!((probed.status, probed.body.len()), (200, 0));

    // Pairing: the proof only the code's holder can make, each way. The
    // code is spent.
    let mut straight = Straight::new(&address);
    let key = client_key()?;
    let paired = pair(&mut straight, &code, &key)?;
    let again = straight.ask(
        "POST",
        "/link/clients",
        &[],
        &pairing(&code, &key, code.as_bytes()),
    )?;
    assert_eq!(again.status, 404);

    // A client that isn't the one linked opens no session under its id.
    let stranger = client_key()?;
    let refused = Session::begin(
        Rc::new(RefCell::new(Straight::new(&address))),
        &paired,
        &stranger,
    )
    .err()
    .map(|why| why.to_string())
    .unwrap_or_default();
    assert!(refused.contains("link_signature_invalid"), "{refused}");

    // A session, sealed: a view, which says the link is served here.
    let mut session = Session::begin(Rc::new(RefCell::new(straight)), &paired, &key)?;
    let settings = session.read("runx://settings")?;
    assert_eq!(settings["link"]["served"], address.as_str(), "{settings}");
    assert!(settings["link"].get("relay").is_none(), "{settings}");
    // The same message again is refused, and served nothing.
    let read = json!({"jsonrpc": "2.0", "id": 50, "method": "resources/read", "params": {"uri": "runx://settings"}});
    let (seq, body) = session.seal("POST", read.to_string().as_bytes());
    let headers = session.sealed_headers(seq);
    assert_eq!(session.ask("POST", &headers, &body)?.status, 200);
    let replayed = session.ask("POST", &headers, &body)?;
    assert_eq!(replayed.status, 409, "{}", replayed.text());

    // Notifications, in the session: runx's own push key, and the person's
    // choices.
    let notify = session.request("runx/notify/read", json!({}))?;
    assert_eq!(notify["key"].as_str().map(str::len), Some(87), "{notify}");
    assert_eq!(notify["on"], json!({"waits": true, "failing": true}));
    let chosen = session.request("runx/notify/choices", json!({"failing": false}))?;
    assert_eq!(chosen, json!({"on": {"waits": true, "failing": false}}));
    let refused = session.rpc("runx/notify/choices", json!({"failing": "no"}))?;
    assert_eq!(
        refused["error"]["data"]["code"], "notify_choices_invalid",
        "{refused}"
    );

    // The session's stream holds until the session ends.
    let listening = session.listen()?;
    assert_eq!(listening.status, 200, "{}", listening.text());
    let closed = session.close()?;
    assert_eq!(closed.status, 204, "{}", closed.text());
    while session.unasked()?.is_some() {}
    let after = session.post(&json!({"jsonrpc": "2.0", "id": 51, "method": "ping"}))?;
    assert_eq!(after.status, 404, "{}", after.text());

    let off = runx(&root, &["off"]).output()?;
    assert!(
        off.status.success(),
        "{}",
        String::from_utf8_lossy(&off.stderr)
    );
    on.wait()?;
    Ok(())
}
