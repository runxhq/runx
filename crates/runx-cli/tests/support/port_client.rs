//! A client of the always-on's port, speaking MCP over streamable HTTP as
//! any client does, with the standard library alone: each request a POST
//! answered with its events, and what the server says unasked on one GET it
//! holds open.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{Ipv4Addr, TcpStream};
use std::sync::mpsc;

use serde_json::{Value, json};

type Tested<T> = Result<T, Box<dyn std::error::Error>>;

const PROTOCOL: &str = "2025-06-18";

/// An answer's headers, by lowercase name.
type Headers = Vec<(String, String)>;

/// One session on the port.
pub struct PortClient {
    port: u16,
    token: String,
    session: String,
    next: u64,
}

impl PortClient {
    /// A session on `port`, opened with the home's `token`.
    pub fn connect(port: u16, token: &str) -> Tested<Self> {
        let mut client = Self {
            port,
            token: token.to_owned(),
            session: String::new(),
            next: 1,
        };
        let (headers, _) = client.post(&json!({"jsonrpc": "2.0", "id": 0,
            "method": "initialize", "params": {"protocolVersion": PROTOCOL,
            "capabilities": {}, "clientInfo": {"name": "the test", "version": "0"}}}))?;
        client.session = header(&headers, "mcp-session-id").ok_or("no session")?;
        client.post(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
        Ok(client)
    }

    /// What the server answers `method` with `params`.
    pub fn request(&mut self, method: &str, params: Value) -> Tested<Value> {
        let id = self.next;
        self.next += 1;
        let (_, messages) = self.post(&json!({"jsonrpc": "2.0", "id": id,
            "method": method, "params": params}))?;
        let answer = messages
            .into_iter()
            .find(|message| message["id"] == id)
            .ok_or_else(|| format!("no answer to {method}"))?;
        match answer.get("error") {
            Some(error) => Err(format!("{method}: {error}").into()),
            None => Ok(answer["result"].clone()),
        }
    }

    /// The JSON documents of view `uri`, one a workspace it spans.
    pub fn read(&mut self, uri: &str) -> Tested<Vec<Value>> {
        let read = self.request("resources/read", json!({"uri": uri}))?;
        read["contents"]
            .as_array()
            .ok_or_else(|| format!("{uri}: {read}"))?
            .iter()
            .map(|content| {
                let text = content["text"].as_str().ok_or("a view is text")?;
                Ok(serde_json::from_str(text)?)
            })
            .collect()
    }

    /// What tool `name` answers `arguments` with.
    pub fn call(&mut self, name: &str, arguments: Value) -> Tested<Value> {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
    }

    /// What `found` finds in view `uri`, watched from now: it's asked of the
    /// view as read now, and again each time the server says it moved. The
    /// server tells a view once until its client reads it, so the view is
    /// read before each ask, and whatever moves it after that read is told.
    pub fn until<T>(
        &mut self,
        uri: &str,
        mut found: impl FnMut(Vec<Value>) -> Tested<Option<T>>,
    ) -> Tested<T> {
        let moved = self.watch()?;
        // The server speaks 2025-06-18, whose subscription is resources/subscribe.
        self.request("resources/subscribe", json!({"uri": uri}))?;
        loop {
            if let Some(found) = found(self.read(uri)?)? {
                return Ok(found);
            }
            moved
                .recv()
                .map_err(|_| format!("the server stopped telling that {uri} moved"))?;
        }
    }

    /// Each view the server says changed, as it says so; the channel ends
    /// when the server does.
    fn watch(&self) -> Tested<mpsc::Receiver<String>> {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port))?;
        write!(
            stream,
            "GET /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {}\r\nAccept: text/event-stream\r\nMcp-Session-Id: {}\r\nMcp-Protocol-Version: {PROTOCOL}\r\n\r\n",
            self.token, self.session
        )?;
        let mut reader = BufReader::new(stream);
        let (status, headers) = head(&mut reader)?;
        if status != 200 {
            return Err(format!("the server held no stream: {status}").into());
        }
        let chunked = is_chunked(&headers);
        let (changes, changed) = mpsc::channel();
        std::thread::spawn(move || {
            let mut events = Events::default();
            while let Ok(Some(piece)) = next_piece(&mut reader, chunked) {
                for message in events.take(&piece) {
                    if message["method"] == "notifications/resources/updated"
                        && let Some(uri) = message["params"]["uri"].as_str()
                        && changes.send(uri.to_owned()).is_err()
                    {
                        return;
                    }
                }
            }
        });
        Ok(changed)
    }

    /// Post `message`, and the headers and messages it was answered with.
    fn post(&self, message: &Value) -> Tested<(Headers, Vec<Value>)> {
        let body = message.to_string();
        let session = if self.session.is_empty() {
            String::new()
        } else {
            format!(
                "Mcp-Session-Id: {}\r\nMcp-Protocol-Version: {PROTOCOL}\r\n",
                self.session
            )
        };
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port))?;
        write!(
            stream,
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\n{session}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.token,
            body.len()
        )?;
        let mut reader = BufReader::new(stream);
        let (status, headers) = head(&mut reader)?;
        let chunked = is_chunked(&headers);
        let mut text = String::new();
        while let Some(piece) = next_piece(&mut reader, chunked)? {
            text.push_str(&piece);
        }
        if !(200..300).contains(&status) {
            return Err(format!("the server answered {status}: {text}").into());
        }
        let messages = if header(&headers, "content-type")
            .is_some_and(|kind| kind.starts_with("text/event-stream"))
        {
            Events::default().take(&text)
        } else if text.trim().is_empty() {
            Vec::new()
        } else {
            vec![serde_json::from_str(&text)?]
        };
        Ok((headers, messages))
    }
}

fn header(headers: &Headers, name: &str) -> Option<String> {
    headers
        .iter()
        .find_map(|(key, value)| (key == name).then(|| value.clone()))
}

fn is_chunked(headers: &Headers) -> bool {
    header(headers, "transfer-encoding").is_some_and(|coding| coding.contains("chunked"))
}

/// An answer's status, and its headers by lowercase name.
fn head(reader: &mut BufReader<TcpStream>) -> Tested<(u16, Headers)> {
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let status = line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| format!("not an HTTP answer: {line}"))?;
    let mut headers = Vec::new();
    loop {
        line.clear();
        reader.read_line(&mut line)?;
        let line = line.trim_end();
        if line.is_empty() {
            return Ok((status, headers));
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
    }
}

/// The body's next piece as it arrives; none once it ends.
fn next_piece(reader: &mut BufReader<TcpStream>, chunked: bool) -> Tested<Option<String>> {
    if !chunked {
        let mut buffer = [0_u8; 8192];
        let read = reader.read(&mut buffer)?;
        return Ok((read > 0).then(|| String::from_utf8_lossy(&buffer[..read]).into_owned()));
    }
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let size = usize::from_str_radix(line.trim().split(';').next().unwrap_or_default(), 16)?;
    if size == 0 {
        return Ok(None);
    }
    let mut chunk = vec![0_u8; size + 2];
    reader.read_exact(&mut chunk)?;
    chunk.truncate(size);
    Ok(Some(String::from_utf8(chunk)?))
}

/// Server-sent events as their pieces arrive: each whole event's data, read
/// as a JSON message, and none for a keep-alive or a priming event.
#[derive(Default)]
struct Events(String);

impl Events {
    fn take(&mut self, piece: &str) -> Vec<Value> {
        self.0.push_str(&piece.replace("\r\n", "\n"));
        let mut messages = Vec::new();
        while let Some(end) = self.0.find("\n\n") {
            let event = self.0[..end].to_owned();
            self.0.drain(..end + 2);
            let data = event
                .lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .map(|data| data.strip_prefix(' ').unwrap_or(data))
                .collect::<Vec<_>>()
                .join("\n");
            if let Ok(message) = serde_json::from_str(&data) {
                messages.push(message);
            }
        }
        messages
    }
}
