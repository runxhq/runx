//! The link (`docs/link.md`), against a relay of the test's own: `runx
//! link` registers and prints a code, a client proves its key with it, and
//! the person's signed answer reaches the run; a message the client didn't
//! sign, or sent before, is refused. While linked, the home tells its
//! relay what waits on the person, by notice id and kind alone.

use std::cell::RefCell;
use std::fs;
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::Path;

use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};

use crate::registry_fixture::{LoopbackRegistry, Publication};
use crate::support::{temp_root, unsigned_runx_command_at};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
type Socket = WebSocket<TcpStream>;

const SPKI_PREFIX: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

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

thread_local! {
    /// What the home announced waits on the person, as this test's relay
    /// heard it, latest last.
    static HEARD: RefCell<Vec<Value>> = const { RefCell::new(Vec::new()) };
}

/// The relay's next frame from the home, with what waits set aside as heard:
/// the home says it whenever it changes.
fn next(socket: &mut Socket) -> TestResult<Value> {
    loop {
        if let Message::Text(text) = socket.read()? {
            let frame: Value = serde_json::from_str(&text)?;
            match frame.get("attention") {
                Some(waiting) => HEARD.with(|heard| heard.borrow_mut().push(waiting.clone())),
                None => return Ok(frame),
            }
        }
    }
}

/// Read on until the last thing the home said waits is `expected`.
fn heard(socket: &mut Socket, expected: &Value) -> TestResult {
    while HEARD.with(|heard| heard.borrow().last() != Some(expected)) {
        if let Message::Text(text) = socket.read()? {
            let frame: Value = serde_json::from_str(&text)?;
            if let Some(waiting) = frame.get("attention") {
                HEARD.with(|heard| heard.borrow_mut().push(waiting.clone()));
            }
        }
    }
    Ok(())
}

fn send(socket: &mut Socket, frame: Value) -> TestResult {
    socket.send(Message::text(frame.to_string()))?;
    Ok(())
}

/// A client's key, and its messages as it signs them.
struct Client {
    key: EcdsaKeyPair,
    spki: Vec<u8>,
}

impl Client {
    fn new() -> TestResult<Self> {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .map_err(|_| "a key")?;
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .map_err(|_| "a key")?;
        let mut spki = SPKI_PREFIX.to_vec();
        spki.extend_from_slice(key.public_key().as_ref());
        Ok(Self { key, spki })
    }

    fn frame(&self, session: &str, signed_session: &str, message: &Value) -> TestResult<Value> {
        let time = chrono::Utc::now().to_rfc3339();
        let body = message.to_string();
        let signature = self
            .key
            .sign(
                &SystemRandom::new(),
                format!("{time}\n{signed_session}\n{body}").as_bytes(),
            )
            .map_err(|_| "a signature")?;
        Ok(
            json!({"session": session, "signed_session": signed_session, "time": time,
            "signature": b64(signature.as_ref()), "body": body}),
        )
    }
}

/// runx's answer to request `id` in `session`, passing over what else it
/// sends; each notification of the day's change is counted.
fn answer(socket: &mut Socket, id: u64) -> TestResult<Value> {
    loop {
        let frame = next(socket)?;
        if frame["message"]["id"] == id {
            return Ok(frame["message"].clone());
        }
    }
}

/// `runx link` to a relay of the test's own, run with `env`: the relay's
/// socket to runx, once it dials, and the code it printed.
fn linked(root: &Path, env: &[(String, String)]) -> TestResult<(Socket, String)> {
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
    Ok((socket, code))
}

fn code_digest(code: &str) -> String {
    format!(
        "sha256:{}",
        runx_contracts::hex_lower(
            ring::digest::digest(&ring::digest::SHA256, code.as_bytes()).as_ref()
        )
    )
}

/// A linked client's session `s1`, opened and initialized.
struct Session {
    socket: Socket,
    client: Client,
    next: u64,
}

impl Session {
    /// Link a new client by `code`, and open its session.
    fn open(mut socket: Socket, code: &str) -> TestResult<Self> {
        let digest = code_digest(code);
        assert_eq!(next(&mut socket)?["code"], digest.as_str());
        let client = Client::new()?;
        let proof = b64(ring::hmac::sign(
            &ring::hmac::Key::new(ring::hmac::HMAC_SHA256, code.as_bytes()),
            &client.spki,
        )
        .as_ref());
        send(
            &mut socket,
            json!({"link": "l1", "code": digest, "name": "the test",
            "key": b64(&client.spki), "proof": proof}),
        )?;
        let linked = next(&mut socket)?;
        let id = linked["client"]
            .as_str()
            .ok_or_else(|| format!("linked: {linked}"))?
            .to_owned();
        send(&mut socket, json!({"open": "s1", "client": id}))?;
        send(
            &mut socket,
            client.frame(
                "s1",
                "",
                &json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
                    "protocolVersion": "2025-06-18", "capabilities": {},
                    "clientInfo": {"name": "the test", "version": "0"}}}),
            )?,
        )?;
        answer(&mut socket, 0)?;
        send(
            &mut socket,
            client.frame(
                "s1",
                "s1",
                &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            )?,
        )?;
        Ok(Self {
            socket,
            client,
            next: 1,
        })
    }

    /// What runx answers `method` with `params`, signed by the client.
    fn request(&mut self, method: &str, params: Value) -> TestResult<Value> {
        let id = self.next;
        self.next += 1;
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        send(&mut self.socket, self.client.frame("s1", "s1", &message)?)?;
        let answered = answer(&mut self.socket, id)?;
        answered
            .get("result")
            .cloned()
            .ok_or_else(|| format!("{method}: {answered}").into())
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
}

#[test]
fn a_linked_clients_signed_answer_reaches_the_run_and_nothing_else_does() -> TestResult {
    let root = temp_root("runx-link");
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
    let exercised = linked(&root, &[]).and_then(|(socket, code)| exercise(socket, &code, &root));
    let off = runx(&root, &["off"]).output()?;
    assert_eq!(String::from_utf8_lossy(&off.stdout), "runx is off\n");
    exercised
}

fn exercise(mut socket: Socket, code: &str, root: &Path) -> TestResult {
    let digest = code_digest(code);
    let told = next(&mut socket)?;
    assert_eq!(
        told["code"],
        digest.as_str(),
        "runx tells the relay only the code's digest"
    );

    // A key proved by another code is refused; one proved by this code is
    // linked.
    let client = Client::new()?;
    let proof = |key: &[u8]| {
        b64(ring::hmac::sign(
            &ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key),
            &client.spki,
        )
        .as_ref())
    };
    send(
        &mut socket,
        json!({"link": "l1", "code": digest, "name": "the test",
        "key": b64(&client.spki), "proof": proof(b"not the code")}),
    )?;
    let refused = next(&mut socket)?;
    assert_eq!(refused["refused"], "l1", "{refused}");
    send(
        &mut socket,
        json!({"link": "l2", "code": digest, "name": "the test",
        "key": b64(&client.spki), "proof": proof(code.as_bytes())}),
    )?;
    let linked = next(&mut socket)?;
    let id = linked["client"]
        .as_str()
        .ok_or_else(|| format!("linked: {linked}"))?
        .to_owned();

    // A session: initialize, signed before the session existed.
    send(&mut socket, json!({"open": "s1", "client": id}))?;
    let initialize = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "the test", "version": "0"}}});
    send(&mut socket, client.frame("s1", "", &initialize)?)?;
    let initialized = answer(&mut socket, 1)?;
    assert_eq!(
        initialized["result"]["serverInfo"]["name"], "runx",
        "{initialized}"
    );
    send(
        &mut socket,
        client.frame(
            "s1",
            "s1",
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        )?,
    )?;
    send(
        &mut socket,
        client.frame(
            "s1",
            "s1",
            &json!({"jsonrpc": "2.0", "id": 2,
        "method": "resources/subscribe", "params": {"uri": "runx://today"}}),
        )?,
    )?;
    answer(&mut socket, 2)?;

    // The day, read until the loop's wake waits on the person.
    let mut request = 3;
    let today = loop {
        send(
            &mut socket,
            client.frame(
                "s1",
                "s1",
                &json!({"jsonrpc": "2.0", "id": request,
            "method": "resources/read", "params": {"uri": "runx://today"}}),
            )?,
        )?;
        let read = answer(&mut socket, request)?;
        request += 1;
        let today: Value = serde_json::from_str(
            read["result"]["contents"][0]["text"]
                .as_str()
                .ok_or_else(|| format!("{read}"))?,
        )?;
        if today["tally"]["waiting"] == 1 {
            break today;
        }
        // Until the day changes.
        while next(&mut socket)?["message"]["method"] != "notifications/resources/updated" {}
    };
    let waiting = &today["waiting"][0];
    let asked = &waiting["requests"][0]["waited"];
    // The relay hears that one thing waits: its notice and kind, nothing
    // of what it is.
    heard(
        &mut socket,
        &json!([{"notice": waiting["requests"][0]["notice"], "kind": "waits"}]),
    )?;

    // A message the client didn't sign is refused, and so is one sent again.
    let mut forged = client.frame(
        "s1",
        "s1",
        &json!({"jsonrpc": "2.0", "id": request,
        "method": "resources/read", "params": {"uri": "runx://loops"}}),
    )?;
    forged["body"] = json!({"jsonrpc": "2.0", "id": request, "method": "tools/call",
        "params": {"name": "loop_stop", "arguments": {"workspace": waiting["workspace"], "loop": "asking"}}})
        .to_string()
        .into();
    send(&mut socket, forged)?;
    let refused = answer(&mut socket, request)?;
    assert!(
        refused["error"]["message"]
            .as_str()
            .is_some_and(|why| why.contains("signature")),
        "{refused}"
    );
    send(
        &mut socket,
        client.frame(
            "s1",
            "s1",
            &json!({"jsonrpc": "2.0", "id": 2,
        "method": "resources/read", "params": {"uri": "runx://loops"}}),
        )?,
    )?;
    let replayed = answer(&mut socket, 2)?;
    assert!(
        replayed["error"]["message"]
            .as_str()
            .is_some_and(|why| why.contains("before")),
        "{replayed}"
    );

    // The person approves, signed with their key: the run goes on and writes.
    request += 1;
    send(&mut socket, client.frame("s1", "s1", &json!({"jsonrpc": "2.0", "id": request,
        "method": "tools/call", "params": {"name": "answer", "arguments": {
            "workspace": waiting["workspace"], "run": waiting["run"],
            "answers": {"approvals": {asked["address"].as_str().ok_or("an address")?: {
                "request_digest": asked["request_digest"], "approved": true, "reason": "write it"}}}}}}))?)?;
    let approved = answer(&mut socket, request)?;
    assert!(
        approved.get("error").is_none() && approved["result"]["isError"] != json!(true),
        "{approved}"
    );
    while !root.join("told.txt").exists() {
        while next(&mut socket)?["message"]["method"] != "notifications/resources/updated" {}
    }
    // Answered, nothing waits, and the relay hears so.
    heard(&mut socket, &json!([]))?;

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
    let mut read = |uri: &str| -> TestResult<Value> {
        request += 1;
        send(
            &mut socket,
            client.frame(
                "s1",
                "s1",
                &json!({"jsonrpc": "2.0", "id": request,
                    "method": "resources/read", "params": {"uri": uri}}),
            )?,
        )?;
        let read = answer(&mut socket, request)?;
        Ok(serde_json::from_str(
            read["result"]["contents"][0]["text"]
                .as_str()
                .ok_or_else(|| format!("{uri}: {read}"))?,
        )?)
    };
    let today = read(&day)?;
    let decided = &today["decided"][0]["what"];
    assert_eq!(decided["kind"], "answer", "{today}");
    assert_eq!(decided["said"], "approved", "{today}");
    assert_eq!(
        decided["value"],
        json!({"approved": true, "reason": "write it"})
    );
    assert_eq!(decided["waited"]["request"], asked["request"], "{today}");
    assert_eq!(decided["after"]["as"], "ended", "{today}");
    let run = read(&run_view)?;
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
    fs::create_dir_all(&root)?;
    write_asking_loop(&root)?;
    assert!(runx(&root, &["start", "asking"]).status()?.success());
    let checked = linked(&root, &[]).and_then(|(socket, code)| {
        let mut session = Session::open(socket, &code)?;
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

/// A linked person browses the registry runx installs from, installs a skill
/// into a workspace and sees it there, is refused its removal while a loop
/// calls it, and removes it once none does.
#[test]
fn a_linked_person_installs_and_removes_a_registry_skill() -> TestResult {
    let root = temp_root("runx-link-registry");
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
        .and_then(|(socket, code)| install_and_remove(Session::open(socket, &code)?, &root));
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
    session.call(
        "loop_remove",
        json!({"workspace": workspace, "loop": "echoing"}),
    )?;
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
