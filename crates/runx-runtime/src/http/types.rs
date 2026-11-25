use std::fmt;

use runx_contracts::JsonValue;

use super::RuntimeHttpError;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

impl HttpMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }
}

#[derive(Clone, Eq, PartialEq)]
pub struct RuntimeHttpHeader {
    pub name: String,
    pub value: String,
    sensitive: bool,
}

impl RuntimeHttpHeader {
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            sensitive: false,
        }
    }

    pub(crate) fn is_sensitive(&self) -> bool {
        self.sensitive || sensitive_header_name(&self.name)
    }

    /// Material presented as authentication is secret regardless of its name.
    pub(crate) fn secret(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            sensitive: true,
        }
    }
}

impl fmt::Debug for RuntimeHttpHeader {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RuntimeHttpHeader")
            .field("name", &self.name)
            .field(
                "value",
                &if self.is_sensitive() {
                    "[redacted]"
                } else {
                    self.value.as_str()
                },
            )
            .finish()
    }
}

#[derive(Clone, Eq, PartialEq)]
pub struct RuntimeHttpRequest {
    pub method: HttpMethod,
    pub url: String,
    pub headers: Vec<RuntimeHttpHeader>,
    /// What's sent, as bytes: text for most protocols, an encrypted message
    /// for some. `None` sends no body, which isn't an empty one.
    pub body: Option<RuntimeHttpBody>,
}

impl RuntimeHttpRequest {
    /// Its body as text, when it has one whose bytes are UTF-8.
    #[must_use]
    pub fn body_text(&self) -> Option<&str> {
        self.body.as_ref().and_then(RuntimeHttpBody::as_text)
    }
}

/// A request's body, the bytes sent. Text reads back as text; bytes that
/// aren't UTF-8 don't.
#[derive(Clone, Eq, PartialEq)]
pub struct RuntimeHttpBody(Vec<u8>);

impl RuntimeHttpBody {
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The body as text, when its bytes are UTF-8.
    #[must_use]
    pub fn as_text(&self) -> Option<&str> {
        std::str::from_utf8(&self.0).ok()
    }
}

impl From<String> for RuntimeHttpBody {
    fn from(text: String) -> Self {
        Self(text.into_bytes())
    }
}

impl From<&str> for RuntimeHttpBody {
    fn from(text: &str) -> Self {
        Self(text.as_bytes().to_vec())
    }
}

impl From<Vec<u8>> for RuntimeHttpBody {
    fn from(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }
}

impl fmt::Debug for RuntimeHttpBody {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "[redacted body of {} bytes]", self.0.len())
    }
}

impl fmt::Debug for RuntimeHttpRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RuntimeHttpRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("headers", &self.headers)
            // The body's own `Debug` is redacted: its length, never its bytes.
            .field("body", &self.body)
            .finish()
    }
}

#[derive(Clone, Eq, PartialEq)]
pub struct RuntimeHttpResponse {
    pub status: u16,
    /// The body, when it is UTF-8 text. A body that isn't is kept whole in
    /// `binary` and this is empty, so it is read as text only where its type
    /// says it is ([`RuntimeHttpResponse::text`]).
    pub body: String,
    /// The body as it arrived, when it isn't UTF-8: a PDF, an image, an
    /// archive, or a page in a legacy encoding.
    pub binary: Option<Vec<u8>>,
    pub headers: Vec<RuntimeHttpHeader>,
    pub body_digest: String,
    pub body_bytes: usize,
}

/// One request-sensitive response available only through the private test
/// registry. Live transports never construct or consume this type.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RuntimeTestHttpExchange {
    pub method: HttpMethod,
    pub url: String,
    pub body: RuntimeTestHttpRequestBody,
    pub response: RuntimeHttpResponse,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RuntimeTestHttpRequestBody {
    None,
    Json(JsonValue),
    Text(String),
}

impl RuntimeHttpResponse {
    #[must_use]
    pub fn new(status: u16, body: impl Into<String>) -> Self {
        let body = body.into();
        Self {
            status,
            body_digest: runx_contracts::sha256_prefixed(body.as_bytes()),
            body_bytes: body.len(),
            body,
            binary: None,
            headers: Vec::new(),
        }
    }

    /// The response body and binary half of one decoded stream of bytes.
    #[must_use]
    pub fn body_of(bytes: Vec<u8>) -> (String, Option<Vec<u8>>) {
        match String::from_utf8(bytes) {
            Ok(text) => (text, None),
            Err(error) => (String::new(), Some(error.into_bytes())),
        }
    }

    /// The body as the text it is. A UTF-8 body is itself. One that isn't,
    /// of a type that is text, is read as its declared charset says: a page
    /// in Latin-1 or Windows-1252, or one that declares none, in Windows-1252,
    /// as a browser reads it, and any other with each bad byte replaced. A
    /// body of a type that isn't text is refused, never shown as text.
    ///
    /// # Errors
    ///
    /// Returns what the body is, when it isn't text.
    pub fn text(&self) -> Result<std::borrow::Cow<'_, str>, String> {
        let Some(bytes) = &self.binary else {
            return Ok(std::borrow::Cow::Borrowed(&self.body));
        };
        let content_type = self
            .headers
            .iter()
            .find(|header| header.name.eq_ignore_ascii_case("content-type"))
            .map(|header| header.value.as_str())
            .unwrap_or_default();
        let mut parts = content_type.split(';');
        let media = parts.next().unwrap_or_default().trim().to_ascii_lowercase();
        let charset = parts
            .filter_map(|part| part.trim().split_once('='))
            .find(|(name, _)| name.trim().eq_ignore_ascii_case("charset"))
            .map(|(_, value)| value.trim().trim_matches('"').to_ascii_lowercase());
        let textual = if media.is_empty() {
            !bytes.iter().take(8192).any(|byte| *byte == 0)
        } else {
            media.starts_with("text/")
                || media.ends_with("+json")
                || media.ends_with("+xml")
                || matches!(
                    media.as_str(),
                    "application/json"
                        | "application/xml"
                        | "application/javascript"
                        | "application/ecmascript"
                        | "application/x-www-form-urlencoded"
                )
        };
        if !textual {
            let named = if media.is_empty() {
                "binary data"
            } else {
                media.as_str()
            };
            return Err(format!("the response is {named}, not text"));
        }
        let western = charset.as_deref().is_none_or(|charset| {
            matches!(
                charset,
                "iso-8859-1" | "latin1" | "l1" | "windows-1252" | "cp1252" | "us-ascii" | "ascii"
            )
        });
        Ok(std::borrow::Cow::Owned(if western {
            bytes.iter().map(|byte| windows_1252(*byte)).collect()
        } else {
            String::from_utf8_lossy(bytes).into_owned()
        }))
    }
}

/// One byte of Windows-1252, the encoding browsers read Latin-1 pages in:
/// Latin-1 but for 0x80 to 0x9F, where it has punctuation and letters.
fn windows_1252(byte: u8) -> char {
    const HIGH: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž',
        '\u{8f}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}',
        'ž', 'Ÿ',
    ];
    match byte {
        0x80..=0x9f => HIGH
            .get(usize::from(byte - 0x80))
            .copied()
            .unwrap_or('\u{fffd}'),
        _ => char::from(byte),
    }
}

impl fmt::Debug for RuntimeHttpResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_names = self
            .headers
            .iter()
            .map(|header| header.name.as_str())
            .collect::<Vec<_>>();
        formatter
            .debug_struct("RuntimeHttpResponse")
            .field("status", &self.status)
            .field("body", &format_args!("{} bytes", self.body.len()))
            .field(
                "binary",
                &self
                    .binary
                    .as_ref()
                    .map(|bytes| format!("{} bytes", bytes.len())),
            )
            .field("header_names", &header_names)
            .field("body_digest", &self.body_digest)
            .field("body_bytes", &self.body_bytes)
            .finish()
    }
}

pub trait RuntimeHttpTransport {
    fn send(&self, request: RuntimeHttpRequest) -> Result<RuntimeHttpResponse, RuntimeHttpError>;

    fn send_limited(
        &self,
        request: RuntimeHttpRequest,
        response_limit: usize,
    ) -> Result<RuntimeHttpResponse, RuntimeHttpError> {
        enforce_response_limit(self.send(request)?, response_limit)
    }

    fn send_idempotent(
        &self,
        request: RuntimeHttpRequest,
    ) -> Result<RuntimeHttpResponse, RuntimeHttpError> {
        self.send(request)
    }
}

fn enforce_response_limit(
    response: RuntimeHttpResponse,
    response_limit: usize,
) -> Result<RuntimeHttpResponse, RuntimeHttpError> {
    if response.body_bytes > response_limit {
        return Err(RuntimeHttpError::ResponseBodyTooLarge {
            limit: response_limit,
        });
    }
    Ok(response)
}

#[derive(Clone, Debug)]
pub struct ReqwestHttpTransport {
    pub(super) client: reqwest::Client,
    pub(super) allow_private_networks: bool,
    /// The deadline each request is given, when its caller set one.
    pub(super) request_timeout: Option<std::time::Duration>,
    /// The most a response body it reads whole may hold: the operator's
    /// `max.http_response_mb` where its caller read it, else that setting's
    /// default. A longer body is refused, never clipped.
    pub(super) response_limit: usize,
}

/// Only the selected local model endpoint is reachable through this transport.
#[derive(Clone, Debug)]
pub struct ExactLoopbackHttpTransport {
    pub(super) inner: ReqwestHttpTransport,
    pub(super) endpoint: String,
}

/// A transport that reads what a local model's server says of how it serves
/// it: only the exact requests it was built for, each on the loopback origin
/// of the model's own endpoint, never anything else. Only runx's own driver,
/// which reads a model's window, makes one.
#[cfg(feature = "agent")]
pub struct LoopbackProbeTransport {
    pub(super) inner: ReqwestHttpTransport,
    pub(super) allowed: Vec<(HttpMethod, String)>,
}

pub(crate) fn sensitive_header_name(name: &str) -> bool {
    let normalized = name.to_ascii_lowercase();
    normalized == "authorization"
        || normalized == "proxy-authorization"
        || normalized == "cookie"
        || normalized == "set-cookie"
        || normalized.contains("token")
        || normalized.contains("secret")
        || normalized.contains("api-key")
}

#[cfg(test)]
mod tests {
    use super::{RuntimeHttpHeader, RuntimeHttpResponse};

    fn response(content_type: Option<&str>, bytes: &[u8]) -> RuntimeHttpResponse {
        let (body, binary) = RuntimeHttpResponse::body_of(bytes.to_vec());
        let mut response = RuntimeHttpResponse::new(200, body);
        response.binary = binary;
        response.headers = content_type
            .map(|value| vec![RuntimeHttpHeader::new("content-type", value)])
            .unwrap_or_default();
        response
    }

    /// A body is read as the text it is: UTF-8 as itself, a legacy Western
    /// page as a browser reads it, and a PDF or an image never as text.
    #[test]
    fn a_body_reads_as_the_text_it_is_and_a_binary_one_is_refused() -> Result<(), String> {
        let utf8 = response(Some("text/html"), "café".as_bytes());
        assert_eq!(utf8.binary, None);
        assert_eq!(utf8.text()?, "café");
        let latin = response(
            Some("text/html; charset=ISO-8859-1"),
            b"caf\xe9 \x93quoted\x94",
        );
        assert_eq!(latin.text()?, "café “quoted”");
        let undeclared = response(None, b"caf\xe9");
        assert_eq!(undeclared.text()?, "café");
        let pdf = response(Some("application/pdf"), b"%PDF-1.7\n\xe2\xe3\xcf\xd3\n");
        assert_eq!(
            pdf.text().err().as_deref(),
            Some("the response is application/pdf, not text")
        );
        assert_eq!(pdf.binary.as_ref().map(Vec::len), Some(14));
        let image = response(None, b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR");
        assert!(image.text().is_err());
        Ok(())
    }
}
