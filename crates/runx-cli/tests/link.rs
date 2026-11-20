//! The link (`docs/link.md`), against a relay of the test's own: `runx
//! link` registers and prints a code, a client proves its key with it, and
//! the person's signed answer reaches the run; a message the client didn't
//! sign, or sent before, is refused.

use std::fs;
use std::path::Path;

use base64::Engine as _;
use futures_util::{SinkExt as _, StreamExt as _};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

use crate::support::{temp_root, unsigned_runx_command_at};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
type Socket = WebSocketStream<TcpStream>;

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
async fn relay(listener: TcpListener) -> Result<Socket, String> {
    serve_relay(listener)
        .await
        .map_err(|error| error.to_string())
}

// The handshake's callback returns tungstenite's own error response, large by
// its design, not by anything here.
#[allow(clippy::result_large_err)]
async fn serve_relay(listener: TcpListener) -> TestResult<Socket> {
    loop {
        let (mut stream, _) = listener.accept().await?;
        let mut head = [0_u8; 4];
        stream.peek(&mut head).await?;
        if &head == b"POST" {
            let mut request = vec![0_u8; 4096];
            let read = stream.read(&mut request).await?;
            assert!(String::from_utf8_lossy(&request[..read]).starts_with("POST /link/homes "));
            let body = json!({"home": "home-1", "secret": "secret-1"}).to_string();
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 201 Created\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await?;
            continue;
        }
        let asked = std::sync::Arc::new(std::sync::Mutex::new(None));
        let held = std::sync::Arc::clone(&asked);
        let socket = tokio_tungstenite::accept_hdr_async(
            stream,
            move |request: &tokio_tungstenite::tungstenite::handshake::server::Request,
                  response| {
                if let Ok(mut held) = held.lock() {
                    *held = Some((
                        request.uri().path().to_owned(),
                        request
                            .headers()
                            .get("authorization")
                            .and_then(|value| value.to_str().ok())
                            .map(str::to_owned),
                    ));
                }
                Ok(response)
            },
        )
        .await?;
        let asked = asked.lock().map_err(|_| "the request")?.clone();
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

async fn next(socket: &mut Socket) -> TestResult<Value> {
    loop {
        if let Message::Text(text) = socket.next().await.ok_or("runx closed the link")?? {
            return Ok(serde_json::from_str(&text)?);
        }
    }
}

async fn send(socket: &mut Socket, frame: Value) -> TestResult {
    socket.send(Message::text(frame.to_string())).await?;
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
async fn answer(socket: &mut Socket, id: u64) -> TestResult<Value> {
    loop {
        let frame = next(socket).await?;
        if frame["message"]["id"] == id {
            return Ok(frame["message"].clone());
        }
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
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0"))?;
    let address = format!("http://{}", listener.local_addr()?);
    let relayed = runtime.spawn(relay(listener));
    let linked = runx(&root, &["link", &address]).output()?;
    let said = String::from_utf8_lossy(&linked.stdout).into_owned();
    assert!(
        linked.status.success(),
        "{}",
        String::from_utf8_lossy(&linked.stderr)
    );
    let code = said
        .split_whitespace()
        .nth(1)
        .ok_or("a code")?
        .replace('-', "");
    let exercised = runtime.block_on(async {
        let socket = relayed
            .await?
            .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?;
        exercise(socket, &code, &root).await
    });
    let off = runx(&root, &["off"]).output()?;
    assert_eq!(String::from_utf8_lossy(&off.stdout), "runx is off\n");
    exercised
}

async fn exercise(mut socket: Socket, code: &str, root: &Path) -> TestResult {
    let digest = format!(
        "sha256:{}",
        runx_contracts::hex_lower(
            ring::digest::digest(&ring::digest::SHA256, code.as_bytes()).as_ref()
        )
    );
    let told = next(&mut socket).await?;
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
    )
    .await?;
    let refused = next(&mut socket).await?;
    assert_eq!(refused["refused"], "l1", "{refused}");
    send(
        &mut socket,
        json!({"link": "l2", "code": digest, "name": "the test",
        "key": b64(&client.spki), "proof": proof(code.as_bytes())}),
    )
    .await?;
    let linked = next(&mut socket).await?;
    let id = linked["client"]
        .as_str()
        .ok_or_else(|| format!("linked: {linked}"))?
        .to_owned();

    // A session: initialize, signed before the session existed.
    send(&mut socket, json!({"open": "s1", "client": id})).await?;
    let initialize = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "the test", "version": "0"}}});
    send(&mut socket, client.frame("s1", "", &initialize)?).await?;
    let initialized = answer(&mut socket, 1).await?;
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
    )
    .await?;
    send(
        &mut socket,
        client.frame(
            "s1",
            "s1",
            &json!({"jsonrpc": "2.0", "id": 2,
        "method": "resources/subscribe", "params": {"uri": "runx://today"}}),
        )?,
    )
    .await?;
    answer(&mut socket, 2).await?;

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
        )
        .await?;
        let read = answer(&mut socket, request).await?;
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
        while next(&mut socket).await?["message"]["method"] != "notifications/resources/updated" {}
    };
    let waiting = &today["waiting"][0];
    let asked = &waiting["requests"][0]["waited"];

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
    send(&mut socket, forged).await?;
    let refused = answer(&mut socket, request).await?;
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
    )
    .await?;
    let replayed = answer(&mut socket, 2).await?;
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
                "request_digest": asked["request_digest"], "approved": true, "reason": "write it"}}}}}}))?).await?;
    let approved = answer(&mut socket, request).await?;
    assert!(
        approved.get("error").is_none() && approved["result"]["isError"] != json!(true),
        "{approved}"
    );
    while !root.join("told.txt").exists() {
        while next(&mut socket).await?["message"]["method"] != "notifications/resources/updated" {}
    }
    Ok(())
}
