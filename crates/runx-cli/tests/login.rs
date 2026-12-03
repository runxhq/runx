//! Device login shows its code on stderr and one final result on stdout.
//! All HTTP responses and credentials in this journey are local fixtures.
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::mpsc;
use std::thread;

use crate::support::{temp_root, unsigned_runx_command_at};

const USER_CODE: &str = "BCDF-GHJK";
const PAGE: &str = "https://runx.test/device";
const COMPLETE: &str = "https://runx.test/device?user_code=BCDF-GHJK";
const DEVICE_CODE: &str = "rxd_fixture_device_code";
const API_TOKEN: &str = "rxk_fixture_login";

#[test]
fn json_login_shows_its_code_before_it_is_allowed() -> Result<(), Box<dyn std::error::Error>> {
    device_login_journey(true)
}

#[test]
fn human_login_shows_its_code_before_it_is_allowed() -> Result<(), Box<dyn std::error::Error>> {
    device_login_journey(false)
}

fn started(device_code: &str, user_code: &str, complete: &str) -> serde_json::Value {
    serde_json::json!({
        "device_code": device_code,
        "user_code": user_code,
        "verification_uri": PAGE,
        "verification_uri_complete": complete,
        "expires_in": 600,
        "interval": 1
    })
}

fn device_login_journey(json: bool) -> Result<(), Box<dyn std::error::Error>> {
    let root = ScratchRoot::new()?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let base_url = format!("http://{address}");
    let (code_seen, code_shown) = mpsc::channel();
    let server = thread::spawn(move || -> Result<(), String> {
        serve_json(
            &listener,
            "/v1/login/device",
            200,
            &started(DEVICE_CODE, USER_CODE, COMPLETE),
        )?;
        // Nobody can allow it until the person has been shown the code. The
        // stderr reader holds the only sender, so this ends when it sends or
        // when the child's stderr closes without the code.
        code_shown
            .recv()
            .map_err(|_| "the code was not shown before the sign-in was allowed".to_owned())?;
        serve_json(
            &listener,
            "/v1/login/device/token",
            400,
            &serde_json::json!({ "code": "authorization_pending", "error": "Waiting." }),
        )?;
        serve_json(
            &listener,
            "/v1/login/device/token",
            200,
            &serde_json::json!({
                "status": "success",
                "principal_id": "user_fixture",
                "credential_id": "cred_fixture",
                "token": API_TOKEN
            }),
        )
    });
    let mut command = unsigned_runx_command_at(&root.0);
    command.args(["login", "--api-base-url", &base_url, "--allow-local-api"]);
    if json {
        command.arg("--json");
    }
    let mut child = ChildGuard(
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?,
    );
    let stdout = child.0.stdout.take().ok_or("missing child stdout")?;
    let stderr = child.0.stderr.take().ok_or("missing child stderr")?;
    let stdout_reader = thread::spawn(move || read_all(stdout));
    let stderr_reader = thread::spawn(move || -> Result<Vec<u8>, String> {
        let mut reader = BufReader::new(stderr);
        let mut output = Vec::new();
        loop {
            let mut line = Vec::new();
            if reader
                .read_until(b'\n', &mut line)
                .map_err(|e| e.to_string())?
                == 0
            {
                return Ok(output);
            }
            if line.strip_suffix(b"\n") == Some(COMPLETE.as_bytes()) {
                let _ignored = code_seen.send(());
            }
            output.extend_from_slice(&line);
        }
    });
    let status = child.0.wait()?;
    release_server(address);
    let stdout = stdout_reader
        .join()
        .map_err(|_| "stdout reader panicked")??;
    let stderr = stderr_reader
        .join()
        .map_err(|_| "stderr reader panicked")??;
    server
        .join()
        .map_err(|_| "login fixture server panicked")??;
    assert!(
        status.success(),
        "login fixture did not complete successfully"
    );
    let prompt = String::from_utf8(stderr)?;
    assert_eq!(
        prompt,
        format!(
            "To sign in, open this page and check it shows {USER_CODE}:\n{COMPLETE}\n\nOr open {PAGE} and enter {USER_CODE}.\n\nWaiting for you to allow it on runx.ai...\n"
        )
    );
    let stdout_text = std::str::from_utf8(&stdout)?;
    if json {
        // from_slice rejects additional JSON documents and trailing prose.
        let result: serde_json::Value = serde_json::from_slice(&stdout)?;
        assert_eq!(
            result,
            serde_json::json!({
                "status": "success",
                "principal_id": "user_fixture",
                "credential_id": "cred_fixture"
            })
        );
    } else {
        assert!(stdout_text.contains("login  success"));
        assert!(stdout_text.contains("user_fixture"));
        assert!(stdout_text.contains("cred_fixture"));
    }
    assert!(!stdout_text.contains(COMPLETE));
    for secret in [DEVICE_CODE, API_TOKEN] {
        assert!(!prompt.contains(secret));
        assert!(!stdout_text.contains(secret));
    }
    let config = fs::read_to_string(root.0.join("home/config.json"))?;
    let config: serde_json::Value = serde_json::from_str(&config)?;
    assert!(config["public"]["api_token_material_id"].as_str().is_some());
    let config = config.to_string();
    assert!(!config.contains(API_TOKEN));
    assert!(!config.contains(DEVICE_CODE));
    Ok(())
}

#[test]
fn json_login_refuses_a_sign_in_it_cannot_confirm() -> Result<(), Box<dyn std::error::Error>> {
    for start in [
        started(DEVICE_CODE, "   ", COMPLETE),
        started("", USER_CODE, COMPLETE),
        started(DEVICE_CODE, USER_CODE, "javascript:alert(1)"),
    ] {
        let root = ScratchRoot::new()?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let base_url = format!("http://{address}");
        let server = thread::spawn(move || serve_json(&listener, "/v1/login/device", 200, &start));
        // No poll is served: a start nobody can confirm fails before polling.
        let mut child = ChildGuard(
            unsigned_runx_command_at(&root.0)
                .args([
                    "login",
                    "--api-base-url",
                    &base_url,
                    "--allow-local-api",
                    "--json",
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?,
        );
        let stdout = child.0.stdout.take().ok_or("missing child stdout")?;
        let stderr = child.0.stderr.take().ok_or("missing child stderr")?;
        let stdout_reader = thread::spawn(move || read_all(stdout));
        let stderr_reader = thread::spawn(move || read_all(stderr));
        let status = child.0.wait()?;
        release_server(address);
        let stdout = stdout_reader
            .join()
            .map_err(|_| "stdout reader panicked")??;
        let stderr = stderr_reader
            .join()
            .map_err(|_| "stderr reader panicked")??;
        server
            .join()
            .map_err(|_| "login fixture server panicked")??;
        assert!(!status.success());
        assert!(stderr.is_empty());
        let result: serde_json::Value = serde_json::from_slice(&stdout)?;
        assert_eq!(result["status"], "failure");
        assert_eq!(result["error"]["code"], "login_failed");
        assert!(
            result["error"]["message"]
                .as_str()
                .ok_or("missing error message")?
                .contains("no page to confirm it on")
        );
        assert!(!root.0.join("home/config.json").exists());
    }
    Ok(())
}

fn read_all(mut input: impl Read) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    input.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    Ok(bytes)
}

/// Once the child has exited no request is coming, so a fixture server still
/// waiting for one is handed an empty connection, which it refuses as a request
/// it didn't expect. A server that has already returned dropped its listener,
/// and the connection is refused.
fn release_server(address: SocketAddr) {
    let _ignored = TcpStream::connect(address);
}

fn serve_json(
    listener: &TcpListener,
    path: &str,
    status: u16,
    body: &serde_json::Value,
) -> Result<(), String> {
    // The child closes the connection when it exits, so a short request ends
    // the read; release_server ends the accept.
    let (mut stream, _) = listener.accept().map_err(|e| e.to_string())?;
    // Consume the entire request so closing the socket does not reset unread data.
    {
        let mut reader = BufReader::new(&mut stream);
        let mut line = String::new();
        reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if line != format!("POST {path} HTTP/1.1\r\n") {
            return Err("unexpected login fixture request path or method".to_owned());
        }
        let mut length = 0usize;
        let mut header_bytes = line.len();
        loop {
            line.clear();
            if reader.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
                return Err("incomplete login fixture request headers".to_owned());
            }
            header_bytes += line.len();
            if header_bytes > 16_384 {
                return Err("oversized login fixture request headers".to_owned());
            }
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse::<usize>().map_err(|e| e.to_string())?;
            }
        }
        if length > 16_384 {
            return Err("oversized login fixture request body".to_owned());
        }
        let mut request_body = vec![0; length];
        reader
            .read_exact(&mut request_body)
            .map_err(|e| e.to_string())?;
    }
    let body = body.to_string();
    let reason = if status == 200 { "OK" } else { "Bad Request" };
    write!(stream, "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}", body.len(), body)
        .map_err(|e| e.to_string())
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ignored = self.0.kill();
        let _ignored = self.0.wait();
    }
}

struct ScratchRoot(PathBuf);

impl ScratchRoot {
    fn new() -> Result<Self, std::io::Error> {
        let root = temp_root("runx-login-journey");
        fs::create_dir_all(&root)?;
        Ok(Self(root))
    }
}

impl Drop for ScratchRoot {
    fn drop(&mut self) {
        let _ignored = fs::remove_dir_all(&self.0);
    }
}
