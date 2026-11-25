//! The `web` driver: the runtime's guarded public web read.
//!
//! One URL is fetched with GET through a transport that refuses private
//! networks. Every redirect is admitted against the call's host allowlist
//! before it is followed, the page is read whole, and it is extracted as text,
//! metadata, links or one JSON document. A refused URL, a transport failure, a
//! non-2xx answer or a page past the operator's ceiling is a rejection: no
//! result stands for a page that was not read in full.
//!
//! The URL is the caller's choice, so this is the one read with a byte
//! ceiling: [`MAX_BYTES_ENV`], set by the operator, never by a skill.

use std::collections::BTreeMap;

use runx_contracts::{JsonNumber, JsonObject, JsonValue};
use serde::Deserialize;
use url::Url;

use crate::http::{
    HttpMethod, RuntimeHttpError, RuntimeHttpHeader, RuntimeHttpRequest, RuntimeHttpResponse,
    RuntimeHttpTransport,
};
use crate::kernel::operation::AdmittedCall;
use crate::kernel::operation::confirm::{Check, Driver, Observed, Unconfirmed, Unperformed};

mod extract;
mod policy;

use policy::{host_allowed, normalize_allowlist, normalized_host, parse_web_url};

const MAX_REDIRECTS: usize = 10;
/// The operator setting that raises or lowers the ceiling on one page.
pub(crate) const MAX_BYTES_ENV: &str = "RUNX_WEB_READ_MAX_BYTES";
const DEFAULT_MAX_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ExtractMode {
    #[default]
    Text,
    Metadata,
    Links,
    /// The body as one JSON document.
    Json,
}

impl ExtractMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Metadata => "metadata",
            Self::Links => "links",
            Self::Json => "json",
        }
    }
}

/// The call input, as the connector's input schema admits it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FetchInput {
    url: String,
    #[serde(default = "any_public_host")]
    allowlist: Vec<String>,
    #[serde(default)]
    extract: ExtractMode,
}

fn any_public_host() -> Vec<String> {
    vec!["*".to_owned()]
}

fn max_bytes(env: &BTreeMap<String, String>) -> Result<usize, Unperformed> {
    let Some(value) = env.get(MAX_BYTES_ENV) else {
        return Ok(DEFAULT_MAX_BYTES);
    };
    value
        .parse::<usize>()
        .ok()
        .filter(|bytes| *bytes > 0)
        .ok_or_else(|| {
            not_sent(
                "invalid_configuration",
                format!("{MAX_BYTES_ENV} must be a positive byte count, got {value:?}"),
            )
        })
}

pub(crate) struct Web<'a> {
    pub transport: &'a dyn RuntimeHttpTransport,
    pub call: &'a AdmittedCall<'a>,
}

impl Driver for Web<'_> {
    fn perform(&self, _item: Option<usize>) -> Result<Observed, Unperformed> {
        fetch(self.transport, self.call.env, self.call.arguments)
    }

    fn check(&self, check: Check, _write: &JsonValue) -> Result<Observed, Unconfirmed> {
        Err(format!("a web read has no {check:?}").into())
    }

    fn result(
        &self,
        write: &JsonValue,
        _confirmed: &[JsonValue],
    ) -> Result<(JsonValue, Option<String>), String> {
        Ok((write.clone(), None))
    }
}

/// Fetch and extract the page `arguments` names.
fn fetch(
    transport: &dyn RuntimeHttpTransport,
    env: &BTreeMap<String, String>,
    arguments: &JsonValue,
) -> Result<Observed, Unperformed> {
    let input = arguments
        .clone()
        .deserialize_into::<FetchInput>()
        .map_err(|error| not_sent("invalid_input", error.to_string()))?;
    let allowlist = normalize_allowlist(&input.allowlist)
        .map_err(|reason| not_sent("invalid_input", reason))?;
    let max_bytes = max_bytes(env)?;
    let start =
        parse_web_url(input.url.trim()).map_err(|reason| not_sent("invalid_input", reason))?;
    admit_host(&start, &allowlist, None)?;
    let (final_url, response, redirects) = follow(transport, start, &allowlist, max_bytes)?;
    if !(200..300).contains(&response.status) {
        return Err(Unperformed::Refused {
            code: "provider_error",
            reason: format!(
                "{final_url} answered HTTP {}{}",
                response.status,
                unread(&response)
            ),
            answer: None,
        });
    }
    let content_type = header(&response, "content-type")
        .unwrap_or_default()
        .to_owned();
    // A page is read as the text it is; a PDF, an image or an archive is
    // refused by its type, never shown as text.
    let text = response.text().map_err(|what| Unperformed::Refused {
        code: "invalid_response",
        reason: format!(
            "{final_url} can't be read as a page: {what}. The web reader reads HTML, text and JSON; read it with a reader for its type, or read another source"
        ),
        answer: None,
    })?;
    let extracted = extract::extract_content(&text, input.extract, &final_url, &content_type)
        .map_err(|reason| Unperformed::Refused {
            code: "invalid_response",
            reason,
            answer: None,
        })?;
    let result = JsonObject::from([
        (
            "final_url".to_owned(),
            JsonValue::String(final_url.to_string()),
        ),
        (
            "status".to_owned(),
            JsonValue::Number(JsonNumber::from(u64::from(response.status))),
        ),
        (
            "content_digest".to_owned(),
            JsonValue::String(response.body_digest.clone()),
        ),
        (
            "extract_mode".to_owned(),
            JsonValue::String(input.extract.as_str().to_owned()),
        ),
        ("extracted".to_owned(), extracted),
        (
            "provenance".to_owned(),
            JsonValue::Object(JsonObject::from([
                (
                    "fetched_at".to_owned(),
                    JsonValue::String(crate::time::now_iso8601()),
                ),
                ("redirects".to_owned(), JsonValue::Array(redirects)),
                (
                    "bytes".to_owned(),
                    JsonValue::Number(JsonNumber::from(response.body_bytes as u64)),
                ),
            ])),
        ),
    ]);
    Ok(Observed {
        value: JsonValue::Object(result),
        evidence: vec![response.body_digest],
    })
}

fn follow(
    transport: &dyn RuntimeHttpTransport,
    start: Url,
    allowlist: &[String],
    max_bytes: usize,
) -> Result<(Url, RuntimeHttpResponse, Vec<JsonValue>), Unperformed> {
    let mut current = start;
    let mut redirects = Vec::new();
    for _ in 0..=MAX_REDIRECTS {
        let response = transport
            .send_limited(
                RuntimeHttpRequest {
                    method: HttpMethod::Get,
                    url: current.to_string(),
                    headers: vec![RuntimeHttpHeader::new(
                        "accept",
                        "text/html, text/plain, application/json;q=0.9, */*;q=0.1",
                    )],
                    body: None,
                },
                max_bytes,
            )
            .map_err(|error| match error {
                RuntimeHttpError::PrivateNetworkUrl { host } => {
                    not_sent("policy_denied", format!("host {host:?} is not publicly routable"))
                }
                RuntimeHttpError::ResponseBodyTooLarge { limit } => Unperformed::Refused {
                    code: "response_too_large",
                    reason: format!("{current} is larger than the {limit}-byte web read ceiling; {MAX_BYTES_ENV} raises it"),
                    answer: None,
                },
                other => Unperformed::MaybeSent {
                    code: "provider_error",
                    reason: other.to_string(),
                },
            })?;
        if !(300..400).contains(&response.status) {
            return Ok((current, response, redirects));
        }
        let location = header(&response, "location").ok_or_else(|| Unperformed::Refused {
            code: "provider_error",
            reason: format!("HTTP {} redirect without a location", response.status),
            answer: None,
        })?;
        let next = current
            .join(location)
            .map_err(|error| error.to_string())
            .and_then(|next| parse_web_url(next.as_str()))
            .map_err(|reason| Unperformed::Refused {
                code: "provider_error",
                reason: format!("invalid redirect URL: {reason}"),
                answer: None,
            })?;
        admit_host(&next, allowlist, Some(&current))?;
        redirects.push(JsonValue::Object(JsonObject::from([
            (
                "status".to_owned(),
                JsonValue::Number(JsonNumber::from(u64::from(response.status))),
            ),
            ("from".to_owned(), JsonValue::String(current.to_string())),
            ("to".to_owned(), JsonValue::String(next.to_string())),
        ])));
        current = next;
    }
    Err(Unperformed::Refused {
        code: "provider_error",
        reason: format!("more than {MAX_REDIRECTS} redirects"),
        answer: None,
    })
}

/// Admit a URL's host against the call's allowlist. A refusal names the host,
/// what the allowlist holds, and the two ways on: name the host, or leave the
/// allowlist out.
fn admit_host(url: &Url, allowlist: &[String], from: Option<&Url>) -> Result<(), Unperformed> {
    let host = normalized_host(url).unwrap_or_default();
    if host_allowed(&host, allowlist) {
        return Ok(());
    }
    let listed = allowlist.join(", ");
    let reached = match from {
        Some(from) => format!("{from} redirects to host {host:?}, which"),
        None => format!("host {host:?}"),
    };
    Err(not_sent(
        "policy_denied",
        format!(
            "{reached} is not in this call's allowlist ({listed}): name it there, or leave allowlist out to read any public page"
        ),
    ))
}

/// What an answer that isn't the page means for whoever asked for it. A site
/// that challenges automated readers is not read around: the reader says so,
/// and the caller reads another source.
fn unread(response: &RuntimeHttpResponse) -> &'static str {
    if header(response, "cf-mitigated").is_some() {
        return ": the site challenges automated readers, so runx cannot read this page; read another source for it";
    }
    match response.status {
        401 | 403 => ": the site refuses this reader; read another source for it",
        404 | 410 => ": there is no page at that address",
        429 => ": the site is limiting reads; read another source, or this one later",
        _ => "",
    }
}

fn header<'a>(response: &'a RuntimeHttpResponse, name: &str) -> Option<&'a str> {
    response
        .headers
        .iter()
        .find(|header| header.name.eq_ignore_ascii_case(name))
        .map(|header| header.value.as_str())
}

fn not_sent(code: &'static str, reason: impl Into<String>) -> Unperformed {
    Unperformed::NotSent {
        code,
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{RuntimeTestHttpExchange, RuntimeTestHttpRequestBody, TestExchanges};

    const URL: &str = "https://fixture.runx.invalid/page";

    fn read(env: &BTreeMap<String, String>) -> Result<Observed, Unperformed> {
        read_at(URL, None, env)
    }

    fn read_at(
        url: &str,
        allowlist: Option<&[&str]>,
        env: &BTreeMap<String, String>,
    ) -> Result<Observed, Unperformed> {
        let exchanges = TestExchanges::new(vec![RuntimeTestHttpExchange {
            method: crate::http::HttpMethod::Get,
            url: url.to_owned(),
            body: RuntimeTestHttpRequestBody::None,
            response: RuntimeHttpResponse::new(200, "0123456789"),
        }]);
        let mut input = JsonObject::from([("url".to_owned(), JsonValue::String(url.to_owned()))]);
        if let Some(allowlist) = allowlist {
            input.insert(
                "allowlist".to_owned(),
                JsonValue::Array(
                    allowlist
                        .iter()
                        .map(|entry| JsonValue::String((*entry).to_owned()))
                        .collect(),
                ),
            );
        }
        fetch(&exchanges, env, &JsonValue::Object(input))
    }

    /// A page the site won't give an automated reader is refused saying so,
    /// and what to do instead.
    #[test]
    fn a_challenged_page_is_refused_saying_to_read_another_source() {
        let mut challenged = RuntimeHttpResponse::new(403, "Just a moment...");
        challenged
            .headers
            .push(RuntimeHttpHeader::new("cf-mitigated", "challenge"));
        let exchanges = TestExchanges::new(vec![RuntimeTestHttpExchange {
            method: crate::http::HttpMethod::Get,
            url: URL.to_owned(),
            body: RuntimeTestHttpRequestBody::None,
            response: challenged,
        }]);
        let input = JsonValue::Object(JsonObject::from([(
            "url".to_owned(),
            JsonValue::String(URL.to_owned()),
        )]));
        assert_eq!(
            refusal(fetch(&exchanges, &BTreeMap::new(), &input)),
            Some((
                "provider_error",
                "https://fixture.runx.invalid/page answered HTTP 403: the site challenges automated readers, so runx cannot read this page; read another source for it".to_owned()
            ))
        );
    }

    /// What a model writes in a call's allowlist: a site's bare name, or the
    /// address it means to read. Either admits the page, and a host the
    /// allowlist leaves out is refused saying how to reach it.
    #[test]
    fn an_allowlist_admits_the_site_it_names_and_says_how_to_reach_another() {
        let www = "https://www.fixture.runx.invalid/news/story";
        let none = BTreeMap::new();
        assert!(read_at(www, Some(&["fixture.runx.invalid"]), &none).is_ok());
        assert!(read_at(www, Some(&[www]), &none).is_ok());
        assert_eq!(
            refusal(read_at(www, Some(&["elsewhere.runx.invalid"]), &none)),
            Some((
                "policy_denied",
                "host \"www.fixture.runx.invalid\" is not in this call's allowlist (elsewhere.runx.invalid): name it there, or leave allowlist out to read any public page".to_owned()
            ))
        );
    }

    /// A refusal's code and reason, or none when the page was read.
    fn refusal(outcome: Result<Observed, Unperformed>) -> Option<(&'static str, String)> {
        match outcome {
            Err(
                Unperformed::NotSent { code, reason } | Unperformed::Refused { code, reason, .. },
            ) => Some((code, reason)),
            _ => None,
        }
    }

    fn code(outcome: Result<Observed, Unperformed>) -> Option<&'static str> {
        match outcome {
            Err(
                Unperformed::NotSent { code, .. }
                | Unperformed::Refused { code, .. }
                | Unperformed::Halted { code, .. }
                | Unperformed::MaybeSent { code, .. },
            ) => Some(code),
            Err(Unperformed::Contradicted(_)) => Some("contradicted"),
            Ok(_) => None,
        }
    }

    #[test]
    fn a_page_is_read_whole_or_refused_past_the_operator_ceiling() {
        let whole = read(&BTreeMap::new()).ok().map(|observed| observed.value);
        let bytes = whole
            .as_ref()
            .and_then(JsonValue::as_object)
            .and_then(|result| result.get("provenance"))
            .and_then(JsonValue::as_object)
            .and_then(|provenance| provenance.get("bytes"))
            .cloned();
        assert_eq!(bytes, Some(JsonValue::Number(JsonNumber::from(10_u64))));

        let ceiling = |value: &str| BTreeMap::from([(MAX_BYTES_ENV.to_owned(), value.to_owned())]);
        assert!(read(&ceiling("10")).is_ok());
        assert_eq!(code(read(&ceiling("9"))), Some("response_too_large"));
        assert_eq!(code(read(&ceiling("0"))), Some("invalid_configuration"));
        assert_eq!(code(read(&ceiling("lots"))), Some("invalid_configuration"));
    }
}
