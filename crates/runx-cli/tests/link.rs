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
use crate::support::{AlwaysOn, temp_root, unsigned_runx_command_at};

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
        let (socket, code) = linked(&root, &[])?;
        let mut session = Session::open(socket, &code)?;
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

#[test]
fn a_linked_clients_signed_answer_reaches_the_run_and_nothing_else_does() -> TestResult {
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
    let read = |socket: &mut Socket, request: &mut u64, uri: &str| -> TestResult<Value> {
        *request += 1;
        send(
            socket,
            client.frame(
                "s1",
                "s1",
                &json!({"jsonrpc": "2.0", "id": *request,
                    "method": "resources/read", "params": {"uri": uri}}),
            )?,
        )?;
        let read = answer(socket, *request)?;
        Ok(serde_json::from_str(
            read["result"]["contents"][0]["text"]
                .as_str()
                .ok_or_else(|| format!("{uri}: {read}"))?,
        )?)
    };
    // The run writes its file before it seals: the day is read again as it
    // changes, until the run the answer took has ended.
    let mut today = read(&mut socket, &mut request, &day)?;
    while today["decided"][0]["what"]["after"]["as"] == "running" {
        while next(&mut socket)?["message"]["method"] != "notifications/resources/updated" {}
        today = read(&mut socket, &mut request, &day)?;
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
    let run = read(&mut socket, &mut request, &run_view)?;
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
    // The server notices the person's edit of the loop as the remove is
    // decided, and a remove that finds the loop moved says to try again.
    let mut unlooped = Value::Null;
    for _ in 0..3 {
        unlooped = session.call(
            "loop_remove",
            json!({"workspace": workspace, "loop": "echoing"}),
        )?;
        if !unlooped
            .to_string()
            .contains("moved while this was decided")
        {
            break;
        }
    }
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
    use runx_runtime::run_record::{RunFilter, list_runs, read_run};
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
    let (ticket, held_loop) = backlog_request(&model, Instant::now() + Duration::from_secs(10))?;
    assert_eq!(ticket, "hold-loop");
    let (socket, code) = linked(root, &config)?;
    socket
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut session = Session::open(socket, &code)?;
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
    let (ticket, held_run) = backlog_request(&model, Instant::now() + Duration::from_secs(10))?;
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
    assert_eq!(
        read_run(&loop_env, loop_root, &neighbor, None)?.run.state,
        RunState::Running
    );

    let queued = list_runs(&env, root, &filter)?;
    let interrupted_loop = list_runs(&loop_env, loop_root, &filter)?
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
        assert_eq!(run.state, RunState::Running);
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
    let paused = read_run(&env, root, parked, None)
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
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut neighbor_position = 0;
    while !pending.is_empty() {
        let (ticket, mut stream) = backlog_request(&model, deadline)?;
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
        let finished = list_runs(&env, root, &filter)?
            .runs
            .into_iter()
            .chain(list_runs(&loop_env, loop_root, &filter)?.runs)
            .filter(|run| {
                accepted.contains_key(run.run_id.as_str())
                    && run.outcome == Some(RunOutcome::Completed)
            })
            .count();
        if finished == accepted.len() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "only {finished} runs completed after restart"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut receipts = BTreeSet::new();
    for (id, ticket) in accepted {
        let (env, root) = if id == interrupted_loop || id == neighbor {
            (&loop_env, loop_root)
        } else {
            (&env, root)
        };
        let read = read_run(env, root, &id, None)?;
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

/// Keep the request open so the caller can decide when the slot is released.
fn backlog_request(
    listener: &TcpListener,
    deadline: std::time::Instant,
) -> TestResult<(String, TcpStream)> {
    use std::io::ErrorKind::WouldBlock;
    use std::time::{Duration, Instant};

    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) if error.kind() == WouldBlock => {
                return Err("model request timed out".into());
            }
            Err(error) => return Err(error.into()),
        }
    };
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let request = runx_runtime::scripted_model::read_chat_request(&mut stream)?;
    let prompt = request["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|message| message["role"] == "user")
        .and_then(|message| message["content"].as_str())
        .ok_or("no prompt")?;
    let context = prompt
        .split_once("Run context (JSON)")
        .and_then(|(_, rest)| rest.split_once(":\n"))
        .ok_or("no run context")?
        .1;
    let context = serde_json::Deserializer::from_str(context)
        .into_iter::<Value>()
        .next()
        .ok_or("no context JSON")??;
    let ticket = context["inputs"]["ticket"].as_str().ok_or("no ticket")?;
    Ok((ticket.to_owned(), stream))
}
