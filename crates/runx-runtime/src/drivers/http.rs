//! The `http` driver: the manifest's requests, sent to its declared hosts with
//! the instance's credential.
//!
//! A read sends its requests, repeating one per item where it declares
//! `each`, and decodes the answers. A write sends its one request. Checking
//! reads are sent as declared and decoded, or reduced to their status where
//! the manifest expects one. Every request is rendered from typed templates
//! straight into the transport request.

use std::cell::{OnceCell, RefCell};
use std::collections::BTreeMap;

use runx_contracts::connector::{
    DecodeStep, HttpImplementation, HttpMethod as ManifestMethod, HttpPageCursorLocation,
    HttpReadback, HttpRequest, RateLimit, TemplateError, TemplateInputs,
};
use runx_contracts::{JsonNumber, JsonObject, JsonValue};
use url::Url;

use crate::http::{
    HttpMethod, RuntimeHttpHeader, RuntimeHttpRequest, RuntimeHttpResponse, RuntimeHttpTransport,
};
use crate::kernel::operation::AdmittedCall;
use crate::kernel::operation::confirm::{
    Check, Driver, Observed, Unconfirmed, Unperformed, at_path, verify,
};
use crate::kernel::operation::hosted::Gateway;

pub(crate) mod auth;
mod oauth2;
mod pages;

/// The status a status-only checking read reports, for the kernel to match.
pub(crate) const STATUS_FIELD: &str = "http_status";

/// The window one declared paged request reads across all its repeated
/// items, past which its cursor says where a further read starts: these
/// pages and items, and as many bytes as one response may hold
/// (`max.http_response_mb`). It's counted in what was read, never in time,
/// so a slow provider gives the same window as a fast one.
const MAX_PAGES: usize = 100;
const MAX_PAGED_ITEMS: usize = 10_000;

/// What the kernel renders a request's purchase as when the request
/// goes through runx Connect. There the kernel renders only to check the
/// request before anything leaves; Connect renders it again with the
/// purchase it alone holds, so this stand-in never reaches a provider.
const CONNECT_PURCHASE: &str = "runx-connect-purchase";

/// Where a rendered request goes.
pub(crate) enum Egress<'a> {
    /// Straight to the provider, with the instance's credential.
    Direct(&'a (dyn RuntimeHttpTransport + Send + Sync)),
    /// Through runx Connect, which renders the same declared request and
    /// presents the grant's credential.
    Connect(&'a Gateway<'a>),
}

pub(crate) struct Http<'a> {
    egress: Egress<'a>,
    call: &'a AdmittedCall<'a>,
    spec: &'a HttpImplementation,
    /// A repeated write's items, rendered once.
    items: OnceCell<Option<Vec<JsonValue>>>,
    recovered: RefCell<Option<Observed>>,
    /// An app token is held only for this admitted operation's checks and
    /// submission. A different call/account never inherits it.
    oauth_token: RefCell<Option<oauth2::Token>>,
}

impl<'a> Http<'a> {
    pub(crate) fn new(
        egress: Egress<'a>,
        call: &'a AdmittedCall<'a>,
        spec: &'a HttpImplementation,
    ) -> Self {
        Self {
            egress,
            call,
            spec,
            items: OnceCell::new(),
            recovered: RefCell::new(None),
            oauth_token: RefCell::new(None),
        }
    }
}

impl Driver for Http<'_> {
    fn items(&self) -> Result<Option<Vec<JsonValue>>, String> {
        if let Some(items) = self.items.get() {
            return Ok(items.clone());
        }
        let each = match (self.call.mutation(), self.spec.requests.as_slice()) {
            (true, [request]) => request.each.as_ref(),
            _ => None,
        };
        let items = match each.map(|each| each.render(&self.inputs(None, None))) {
            None => None,
            Some(Ok(JsonValue::Array(items))) => Some(items),
            Some(Ok(_)) => return Err("each must render to an array".to_owned()),
            Some(Err(error)) => return Err(error.to_string()),
        };
        Ok(self.items.get_or_init(|| items).clone())
    }

    fn perform(&self, item: Option<usize>) -> Result<Observed, Unperformed> {
        let spec = self.spec;
        if let Some(index) = item {
            let items = self.items().map_err(not_sent)?.unwrap_or_default();
            let item = items
                .get(index)
                .ok_or_else(|| not_sent(format!("the batch has no item {index}")))?;
            let request = spec
                .requests
                .as_slice()
                .first()
                .ok_or_else(|| not_sent("the write declares no request".to_owned()))?;
            let response = self.send(request, Some((index, item)), None, None)?;
            return Ok(Observed {
                value: self.answered(&response)?,
                evidence: vec![response.body_digest],
            });
        }
        let mut evidence = Vec::with_capacity(spec.requests.len());
        let mut decoded = Vec::with_capacity(spec.requests.len());
        // A read's later requests render from its earlier answers.
        let mut answers = BTreeMap::new();
        let performed = (|| {
            for request in spec.requests.iter() {
                let earlier = (!request.responses().is_empty()).then_some(&answers);
                let mut page_budget = pages::PageBudget::new(
                    crate::settings::Size::HttpResponse
                        .bytes(self.call.env)
                        .map_err(|error| not_sent(error.to_string()))?,
                );
                let value = match (&request.each, &request.pages) {
                    (Some(each), _) => {
                        let items = match each.render(&self.inputs(None, earlier)) {
                            Ok(JsonValue::Array(items)) => items,
                            Ok(_) => {
                                return Err(not_sent("each must render to an array".to_owned()));
                            }
                            Err(error) => return Err(not_sent(error.to_string())),
                        };
                        let mut repeated = Vec::with_capacity(items.len());
                        // A provider that refused the caller would refuse the
                        // rest too, so they stay unstarted.
                        let mut halted = false;
                        for item in items.iter().enumerate() {
                            let value = if let Some(pages) = &request.pages {
                                if halted {
                                    pages::unstarted()
                                } else {
                                    let settled = self.item_pages(
                                        request,
                                        pages,
                                        item,
                                        earlier,
                                        &mut page_budget,
                                        &mut evidence,
                                    );
                                    halted = settled.halted;
                                    settled.value
                                }
                            } else {
                                let response = self.send(request, Some(item), earlier, None)?;
                                let value = self.answered(&response)?;
                                evidence.push(response.body_digest.clone());
                                value
                            };
                            repeated.push(value);
                        }
                        JsonValue::Array(repeated)
                    }
                    (None, Some(pages)) => {
                        self.pages(request, pages, earlier, &mut page_budget, &mut evidence)?
                    }
                    (None, None) => {
                        let response = self.send(request, None, earlier, None)?;
                        let value = self.answered(&response)?;
                        evidence.push(response.body_digest.clone());
                        value
                    }
                };
                answers.insert(
                    request.id.as_str().to_owned(),
                    JsonObject::from([("json".to_owned(), value.clone())]),
                );
                decoded.push(value);
            }
            Ok::<(), Unperformed>(())
        })();
        if let Err(failure) = performed {
            if !evidence.is_empty() {
                if let Unperformed::Halted {
                    code,
                    reason,
                    retry_at,
                    ..
                } = failure
                {
                    return Err(Unperformed::Halted {
                        code,
                        reason: format!(
                            "an earlier provider request completed before this failure: {reason}"
                        ),
                        retry_at,
                        partial: true,
                    });
                }
                return Err(Unperformed::MaybeSent {
                    code: "partial_read",
                    reason: format!(
                        "an earlier provider request completed before this failure: {}",
                        failure.reason()
                    ),
                });
            }
            return Err(failure);
        }
        let value = match <[JsonValue; 1]>::try_from(decoded) {
            Ok([single]) => single,
            Err(many) => JsonValue::Array(many),
        };
        Ok(Observed { value, evidence })
    }

    fn check(&self, check: Check, write: &JsonValue) -> Result<Observed, Unconfirmed> {
        if matches!(
            check,
            Check::Readback {
                readback: 0,
                item: None
            }
        ) && let Some(observed) = self.recovered.borrow_mut().take()
        {
            return Ok(observed);
        }
        let (readback, responses, item) = match check {
            Check::Precondition(index) => (self.spec.preconditions.get(index), None, None),
            Check::Readback { readback, item } => (
                self.spec.readbacks.get(readback),
                Some(BTreeMap::from([(
                    "write".to_owned(),
                    JsonObject::from([("json".to_owned(), write.clone())]),
                )])),
                match item {
                    Some(index) => Some((
                        index,
                        self.items()?
                            .and_then(|items| items.get(index).cloned())
                            .ok_or_else(|| format!("the batch has no item {index}"))?,
                    )),
                    None => None,
                },
            ),
        };
        let readback =
            readback.ok_or_else(|| format!("the implementation declares no {check:?}"))?;
        let response = self
            .send(
                &readback.request,
                item.as_ref().map(|(index, item)| (*index, item)),
                responses.as_ref(),
                None,
            )
            .map_err(Unconfirmed::from)?;
        let value = match readback.expected_status {
            // A status the provider answers with is compared; one that says
            // it didn't answer the read leaves it unanswered.
            Some(_) => {
                if let Some(halted) = halted(&response, self.spec.rate_limit.as_ref()) {
                    return Err(halted.into());
                }
                if response.status == 408 || response.status >= 500 {
                    return Err(format!(
                        "the provider did not answer the read (HTTP {})",
                        response.status
                    )
                    .into());
                }
                JsonValue::Object(JsonObject::from([(
                    STATUS_FIELD.to_owned(),
                    JsonValue::Number(JsonNumber::from(u64::from(response.status))),
                )]))
            }
            None => decode(
                &response,
                readback.decode.as_deref().unwrap_or(&self.spec.decode),
            )?,
        };
        Ok(Observed {
            value,
            evidence: vec![response.body_digest],
        })
    }

    fn lookup(&self) -> Result<Option<Observed>, Unconfirmed> {
        let check = self
            .spec
            .readbacks
            .first()
            .filter(|check| check.by_key)
            .ok_or("the HTTP implementation can't find a write by its key")?;
        for binding in &check.matches {
            let runx_contracts::connector::ReadbackExpected::Argument { path } = &binding.expected
            else {
                return Err("a lookup must be bound to the original arguments".into());
            };
            if at_path(self.call.arguments, path).is_none_or(|value| value == &JsonValue::Null) {
                return Err("an original argument that identifies the write is missing".into());
            }
        }
        let response = self.send(&check.request, None, None, None)?;
        if response.status == 404 {
            return Ok(None);
        }
        let value = decode(
            &response,
            check.decode.as_deref().unwrap_or(&self.spec.decode),
        )?;
        verify(
            &check.matches,
            self.call.arguments,
            self.call.withheld,
            None,
            &JsonValue::Null,
            &value,
        )?;
        self.recovered.replace(Some(Observed {
            value: value.clone(),
            evidence: vec![response.body_digest],
        }));
        Ok(Some(Observed {
            value,
            evidence: Vec::new(),
        }))
    }

    fn result(
        &self,
        write: &JsonValue,
        confirmed: &[JsonValue],
    ) -> Result<(JsonValue, Option<String>), String> {
        // What a purchase bought reaches the kernel only as runx Connect's
        // evidence of the hold; a value there is refused, never recorded.
        for path in &self.call.held {
            let evidence = at_path(write, path)
                .and_then(JsonValue::as_object)
                .is_some_and(|value| {
                    value.len() == 1
                        && value.contains_key(runx_contracts::connector::LEASE_EVIDENCE_KEY)
                });
            if !evidence {
                return Err(format!(
                    "the answer carries no hold evidence at {path}; a held value never reaches the kernel"
                ));
            }
        }
        let readbacks = if self.call.mutation() {
            confirmed.to_vec()
        } else {
            vec![write.clone()]
        };
        let source = JsonValue::Object(JsonObject::from([
            ("acknowledgement".to_owned(), write.clone()),
            ("readbacks".to_owned(), JsonValue::Array(readbacks)),
        ]));
        let result = self
            .spec
            .result_paths
            .iter()
            .map(|(field, path)| {
                at_path(&source, path)
                    .cloned()
                    .map(|value| (field.clone(), value))
                    .ok_or_else(|| format!("result path {path:?} is missing"))
            })
            .collect::<Result<JsonObject, _>>()?;
        // A write the provider gives no id, a batch or an acknowledgement
        // without one, is identified by the key it was sent with, which is
        // stable for its intent. Its answer cannot identify it: two
        // different writes may be answered alike.
        let operation_id = match self.spec.operation_id_path.as_deref() {
            None if self.call.mutation() => Some(format!(
                "http:{}",
                self.call
                    .idempotency_key
                    .ok_or("a write is sent with an idempotency key")?
            )),
            Some(path) => Some(
                at_path(write, path)
                    .and_then(scalar_string)
                    .ok_or_else(|| format!("operation id path {path:?} is missing"))?,
            ),
            None => None,
        };
        Ok((JsonValue::Object(result), operation_id))
    }
}

/// The status-only expectation of a checking read, as a match on what
/// [`Http::check`] reports.
pub(crate) fn status_match(
    readback: &HttpReadback,
) -> Option<runx_contracts::connector::ReadbackMatch> {
    readback
        .expected_status
        .map(|status| runx_contracts::connector::ReadbackMatch {
            expected: runx_contracts::connector::ReadbackExpected::Literal {
                value: JsonValue::Number(JsonNumber::from(u64::from(status))),
            },
            observed: STATUS_FIELD.to_owned().into(),
        })
}

impl Http<'_> {
    fn inputs<'a>(
        &'a self,
        item: Option<&'a JsonValue>,
        responses: Option<&'a BTreeMap<String, JsonObject>>,
    ) -> TemplateInputs<'a> {
        TemplateInputs {
            arguments: Some(self.call.arguments),
            parameters: Some(self.call.parameters),
            responses,
            item,
            idempotency_key: self.call.idempotency_key,
            // Sent directly there is no purchase, so a request that
            // sends one fails closed.
            purchase_id: match self.egress {
                Egress::Connect(_) => Some(CONNECT_PURCHASE),
                Egress::Direct(_) => None,
            },
            ..TemplateInputs::default()
        }
    }

    /// Render one declared request, for `item` (its position and value) of a
    /// repeated request or at the `cursor` of a paged one, and send it. The
    /// kernel renders on both placements, so every rendering error stops a
    /// request before anything leaves.
    fn send(
        &self,
        request: &HttpRequest,
        item: Option<(usize, &JsonValue)>,
        responses: Option<&BTreeMap<String, JsonObject>>,
        cursor: Option<&JsonValue>,
    ) -> Result<RuntimeHttpResponse, Unperformed> {
        let mut rendered = self
            .render(request, item.map(|(_, item)| item), responses, cursor)
            .map_err(not_sent)?;
        let transport = match self.egress {
            Egress::Direct(transport) => transport,
            Egress::Connect(gateway) => {
                return gateway.send(request.id.as_str(), item.map(|(index, _)| index), responses);
            }
        };
        if let Some(secret) = self.call.credential
            && let Some(presentation) = self.spec.auth.get(&secret.name)
            && let Some(header) = oauth2::authorization(
                presentation,
                secret,
                transport,
                &self.oauth_token,
                &TemplateInputs {
                    arguments: Some(self.call.arguments),
                    parameters: Some(self.call.parameters),
                    ..TemplateInputs::default()
                },
                self.spec.allowed_hosts.as_slice(),
            )
            .map_err(not_sent)?
        {
            rendered.headers.push(header);
        }
        // Sent once: a read's cost is not declared, so repeating it is not
        // free to assume. The transport repeats only what HTTP defines as
        // safe to repeat.
        transport
            .send(rendered)
            .map_err(|error| Unperformed::MaybeSent {
                code: "transport_failed",
                reason: error.to_string(),
            })
    }

    fn render(
        &self,
        request: &HttpRequest,
        item: Option<&JsonValue>,
        responses: Option<&BTreeMap<String, JsonObject>>,
        cursor: Option<&JsonValue>,
    ) -> Result<RuntimeHttpRequest, String> {
        let instance = match self.egress {
            Egress::Direct(_) => Some(self),
            Egress::Connect(_) => None,
        };
        render_request(
            self.spec,
            request,
            &self.inputs(item, responses),
            cursor,
            instance,
        )
    }

    /// A call's answer, decoded. A rate limit, a refused credential or a
    /// billing hold halts the caller. Any other 4xx but a timeout is the
    /// provider refusing the request; billing still follows the declared
    /// basis. An answer that cannot be decoded may have acted or charged.
    fn answered(&self, response: &RuntimeHttpResponse) -> Result<JsonValue, Unperformed> {
        if let Some(halted) = halted(response, self.spec.rate_limit.as_ref()) {
            return Err(halted);
        }
        if let Some(result) = &self.spec.result_on
            && response.status == result.status
            && let Ok(JsonValue::Object(answer)) = serde_json::from_str(&response.body)
            && result
                .fields
                .iter()
                .all(|(name, value)| answer.get(name) == Some(value))
        {
            return Ok(JsonValue::Object(result.fields.clone()));
        }
        decode(response, &self.spec.decode).map_err(|reason| match response.status {
            400..=499 if response.status != 408 => Unperformed::Refused {
                code: "provider_rejected",
                reason,
                answer: if self
                    .spec
                    .decode
                    .iter()
                    .any(|step| matches!(step, DecodeStep::Project { .. }))
                {
                    decode_body(response, &self.spec.decode).ok()
                } else {
                    serde_json::from_str::<JsonValue>(&response.body).ok()
                },
            },
            _ => Unperformed::MaybeSent {
                code: "invalid_response",
                reason,
            },
        })
    }

    fn authorization(
        &self,
        method: HttpMethod,
        url: &Url,
    ) -> Result<Option<RuntimeHttpHeader>, String> {
        if self.spec.auth.is_empty() {
            return Ok(None);
        }
        let secret = self
            .call
            .credential
            .ok_or("the implementation authenticates but the instance delivered no credential")?;
        let presentation = self.spec.auth.get(&secret.name).ok_or_else(|| {
            format!(
                "the implementation does not say how credential {} authenticates",
                secret.name
            )
        })?;
        auth::credential_header(presentation, secret, method, url)
    }

    /// Place the instance's credential in the request body, when its
    /// implementation presents it there.
    fn credential_body(&self, body: Option<&mut JsonValue>) -> Result<(), String> {
        let Some(secret) = self.call.credential else {
            return Ok(());
        };
        match self.spec.auth.get(&secret.name) {
            Some(presentation) => auth::credential_body(presentation, secret, body),
            None => Ok(()),
        }
    }

    /// The URL the instance's credential stands for, when its implementation
    /// presents the credential as the request URL.
    fn credential_url(&self, declared: &Url) -> Result<Option<Url>, String> {
        let Some(secret) = self.call.credential else {
            return Ok(None);
        };
        match self.spec.auth.get(&secret.name) {
            Some(presentation) => auth::credential_url(presentation, secret, declared),
            None => Ok(None),
        }
    }
}

/// One declared request as runx Connect is asked to send it: by its id, with
/// the element of a repeated write by position and, for a write's checking
/// read, the write's answers.
pub(crate) struct DeclaredCall<'a> {
    pub request: &'a str,
    pub arguments: &'a JsonValue,
    pub parameters: Option<&'a JsonObject>,
    pub idempotency_key: Option<&'a str>,
    /// The purchase Connect holds for the call's run.
    pub purchase_id: Option<&'a str>,
    pub item: Option<usize>,
    pub responses: Option<&'a BTreeMap<String, JsonObject>>,
}

/// The same object-member traversal serves body cursors and credential
/// injection. Existing array parents can be addressed by canonical indices;
/// no missing parent is created and the target is always an object member.
fn body_parent<'a>(
    body: Option<&'a mut JsonValue>,
    parent: &[String],
) -> Result<&'a mut JsonObject, String> {
    let mut node = body.ok_or("the request has no body at the declared member")?;
    for segment in parent {
        let next = match node {
            JsonValue::Object(object) => object.get_mut(segment),
            JsonValue::Array(values)
                if segment == "0"
                    || !segment.is_empty()
                        && !segment.starts_with('0')
                        && segment.bytes().all(|value| value.is_ascii_digit()) =>
            {
                segment
                    .parse::<usize>()
                    .ok()
                    .and_then(|index| values.get_mut(index))
            }
            _ => None,
        };
        node = next.ok_or("the request body has no value at the declared parent")?;
    }
    match node {
        JsonValue::Object(object) => Ok(object),
        _ => Err("the request body has no object at the declared parent".to_owned()),
    }
}

/// Render a declared request as runx Connect does, after
/// `renderDeclaredRequest` in `packages/contracts/src/connector.ts`. It
/// carries no credential: Connect's gateway presents the grant's.
pub(crate) fn render_declared(
    spec: &HttpImplementation,
    call: &DeclaredCall<'_>,
) -> Result<RuntimeHttpRequest, String> {
    let checks = || spec.preconditions.iter().chain(&spec.readbacks);
    let request = spec
        .requests
        .iter()
        .chain(checks().map(|check| &check.request))
        .find(|candidate| candidate.id.as_str() == call.request)
        .ok_or_else(|| format!("the implementation declares no request {}", call.request))?;
    let base = TemplateInputs {
        arguments: Some(call.arguments),
        parameters: call.parameters,
        idempotency_key: call.idempotency_key,
        purchase_id: call.purchase_id,
        ..TemplateInputs::default()
    };
    let item = call
        .item
        .map(|index| {
            // A checking read of a repeated write binds the write's item.
            let each = request
                .each
                .as_ref()
                .or_else(|| {
                    checks()
                        .any(|check| check.request.id == request.id)
                        .then(|| spec.requests.iter().find_map(|write| write.each.as_ref()))
                        .flatten()
                })
                .ok_or_else(|| format!("request {} does not repeat", request.id))?;
            match each.render(&base).map_err(|error| error.to_string())? {
                JsonValue::Array(mut items) if index < items.len() => Ok(items.swap_remove(index)),
                JsonValue::Array(_) => Err(format!("the batch has no item {index}")),
                _ => Err("each must render to an array".to_owned()),
            }
        })
        .transpose()?;
    let inputs = TemplateInputs {
        item: item.as_ref(),
        responses: call.responses,
        ..base
    };
    render_request(spec, request, &inputs, None, None)
}

/// Render one declared request from `inputs`: its URL, checked against the
/// implementation's hosts, its query, headers and body. Sent directly, the
/// `instance` places its credential where the implementation presents it;
/// through runx Connect there is none, since Connect's gateway presents the
/// grant's.
fn render_request(
    spec: &HttpImplementation,
    request: &HttpRequest,
    inputs: &TemplateInputs<'_>,
    cursor: Option<&JsonValue>,
    instance: Option<&Http<'_>>,
) -> Result<RuntimeHttpRequest, String> {
    let written = request
        .url
        .render_string(inputs)
        .map_err(|error| error.to_string())?;
    let mut url = Url::parse(&written)
        .map_err(|error| format!("request {} has an invalid URL: {error}", request.id))?;
    // What is sent is what admission checked: parsing may percent-encode the
    // path, but a dot segment it resolves or a backslash it reads as a slash
    // would send the request to another resource.
    if !written_path(&written).is_some_and(|path| same_path(path, url.path())) {
        return Err(format!(
            "request {} has a URL whose path changes when parsed",
            request.id
        ));
    }
    // A credential that is the endpoint itself replaces the declared URL,
    // which it must extend; the checks below hold for it as for any URL.
    if let Some(instance) = instance
        && let Some(credential_url) = instance.credential_url(&url)?
    {
        url = credential_url;
    }
    // A fragment never reaches the server: a URL carrying one names a
    // request other than the one sent.
    if url.fragment().is_some() {
        return Err(format!("request {} has a URL fragment", request.id));
    }
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    if url.scheme() != "https"
        || !spec
            .allowed_hosts
            .iter()
            .any(|allowed| runx_contracts::connector::host_allowed(allowed.as_str(), &host))
    {
        return Err(format!(
            "request {} targets a host the implementation does not allow",
            request.id
        ));
    }
    // A page after the first carries the cursor in place of whatever the
    // call started from.
    let paged = match (cursor, request.pages.as_ref()) {
        (Some(cursor), Some(pages)) if pages.next.location == HttpPageCursorLocation::Query => {
            Some((
                pages.next.param.as_str(),
                scalar_string(cursor).ok_or("a page cursor must be a scalar")?,
            ))
        }
        _ => None,
    };
    if let Some((param, _)) = &paged {
        let retained: Vec<_> = url
            .query_pairs()
            .filter(|(name, _)| name != param)
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
        url.set_query(None);
        if !retained.is_empty() {
            url.query_pairs_mut().extend_pairs(retained);
        }
    }
    // A query parameter is optional: one whose argument the call does not
    // carry is not sent, and a request that sends none has no query.
    let mut pairs = Vec::with_capacity(request.query.len() + 1);
    let mut cursor_sent = false;
    for (name, template) in &request.query {
        if let Some((param, cursor)) = &paged
            && *param == name
        {
            pairs.push(((*param).to_owned(), cursor.to_owned()));
            cursor_sent = true;
            continue;
        }
        let value = match template.render(inputs) {
            Ok(value) => value,
            Err(TemplateError::Unavailable {
                binding: "$argument",
                ..
            }) => continue,
            Err(error) => return Err(error.to_string()),
        };
        if let Some(value) = scalar_string(&value) {
            pairs.push((name.clone(), value));
        }
    }
    if let Some((param, cursor)) = paged
        && !cursor_sent
    {
        pairs.push((param.to_owned(), cursor.to_owned()));
    }
    if !pairs.is_empty() {
        url.query_pairs_mut().extend_pairs(pairs);
    }
    let method = match request.http_method {
        ManifestMethod::Get => HttpMethod::Get,
        ManifestMethod::Post => HttpMethod::Post,
        ManifestMethod::Put => HttpMethod::Put,
        ManifestMethod::Patch => HttpMethod::Patch,
        ManifestMethod::Delete => HttpMethod::Delete,
    };
    let mut headers = Vec::with_capacity(request.headers.len() + 2);
    for (name, template) in &request.headers {
        // A header bound to an argument the call leaves out isn't sent, as a
        // query parameter isn't.
        let value = match template.render_string(inputs) {
            Ok(value) => value,
            Err(TemplateError::Unavailable {
                binding: "$argument",
                ..
            }) => continue,
            Err(error) => return Err(error.to_string()),
        };
        headers.push(RuntimeHttpHeader::new(name.clone(), value));
    }
    let mut body = request
        .body
        .as_ref()
        .map(|template| template.render(inputs))
        .transpose()
        .map_err(|error| error.to_string())?;
    if let (Some(cursor), Some(pages)) = (cursor, request.pages.as_ref())
        && pages.next.location == HttpPageCursorLocation::Body
    {
        pages::place_body_cursor(body.as_mut(), pages.next.param.as_str(), cursor)?;
    }
    if let Some(instance) = instance {
        instance.credential_body(body.as_mut())?;
    }
    if body.is_some() {
        headers.retain(|header| !header.name.eq_ignore_ascii_case("content-type"));
    }
    let body = match (body, request.body_encoding) {
        (Some(JsonValue::Object(fields)), runx_contracts::connector::HttpBodyEncoding::Form) => {
            // A form body is bytes a provider reads, never a model: its
            // fields go in name order, the same bytes whatever order the
            // object was built in, so the payload a person approved and the
            // exchange a replay holds match byte for byte.
            let mut fields: Vec<(String, JsonValue)> = fields.into_iter().collect();
            fields.sort_by(|(left, _), (right, _)| left.cmp(right));
            let mut form = url::form_urlencoded::Serializer::new(String::new());
            for (name, value) in fields {
                let value = match value {
                    JsonValue::String(value) => value,
                    JsonValue::Number(value) => value.to_string(),
                    JsonValue::Bool(value) => value.to_string(),
                    _ => {
                        return Err(
                            "a form field must render to a string, number or boolean".to_owned()
                        );
                    }
                };
                form.append_pair(&name, &value);
            }
            headers.push(RuntimeHttpHeader::new(
                "content-type",
                "application/x-www-form-urlencoded",
            ));
            Some(form.finish())
        }
        (Some(_), runx_contracts::connector::HttpBodyEncoding::Form) => {
            return Err("a form body must render to an object".to_owned());
        }
        (Some(value), runx_contracts::connector::HttpBodyEncoding::Json) => {
            headers.push(RuntimeHttpHeader::new("content-type", "application/json"));
            Some(serde_json::to_string(&value).map_err(|error| error.to_string())?)
        }
        (None, _) => None,
    };
    if let Some(instance) = instance
        && let Some(header) = instance.authorization(method, &url)?
    {
        headers.push(header);
    }
    Ok(RuntimeHttpRequest {
        method,
        url: url.to_string(),
        headers,
        body: body.map(Into::into),
    })
}

/// The path a URL is written with: after its authority, up to its query or
/// fragment. A URL not written `scheme://authority` has none to compare.
fn written_path(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("://")?;
    let path = &rest[rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len())..];
    Some(&path[..path.find(['?', '#']).unwrap_or(path.len())])
}

/// Whether a parsed path is the written one apart from percent-encoding. An
/// empty written path is the root.
fn same_path(written: &str, parsed: &str) -> bool {
    let written = if written.is_empty() { "/" } else { written };
    percent_decoded(written) == percent_decoded(parsed)
}

/// A path's bytes, each percent escape as the byte it stands for.
fn percent_decoded(path: &str) -> Vec<u8> {
    let mut decoded = Vec::with_capacity(path.len());
    let mut rest = path.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        let escape = match tail {
            [high, low, after @ ..] if byte == b'%' => char::from(*high)
                .to_digit(16)
                .zip(char::from(*low).to_digit(16))
                .and_then(|(high, low)| u8::try_from(high * 16 + low).ok())
                .map(|escaped| (escaped, after)),
            _ => None,
        };
        let (byte, after) = escape.unwrap_or((byte, tail));
        decoded.push(byte);
        rest = after;
    }
    decoded
}

/// The answer of a request whose status refuses the caller rather than the
/// request: a rate limit, a credential the provider does not accept, or an
/// account on a billing hold.
fn halted(response: &RuntimeHttpResponse, rate_limit: Option<&RateLimit>) -> Option<Unperformed> {
    match response.status {
        429 => {
            let retry_at = rate_limit
                .and_then(|rate_limit| header(response, rate_limit.reset_header.as_str()))
                .and_then(|value| value.trim().parse::<i64>().ok())
                .filter(|seconds| *seconds > 0)
                .map(crate::time::iso8601_from_unix_seconds);
            Some(Unperformed::Halted {
                code: "rate_limited",
                reason: match &retry_at {
                    Some(at) => format!("the provider rate limited the request until {at}"),
                    None => "the provider rate limited the request".to_owned(),
                },
                retry_at,
                partial: false,
            })
        }
        401 => Some(Unperformed::Halted {
            code: "unauthorized",
            reason: "the provider did not accept the credential (HTTP 401)".to_owned(),
            retry_at: None,
            partial: false,
        }),
        402 => Some(Unperformed::Halted {
            code: "billing_required",
            reason: "the provider holds the account until its billing is settled (HTTP 402)"
                .to_owned(),
            retry_at: None,
            partial: false,
        }),
        _ => None,
    }
}

fn header<'a>(response: &'a RuntimeHttpResponse, name: &str) -> Option<&'a str> {
    response
        .headers
        .iter()
        .find(|header| header.name.eq_ignore_ascii_case(name))
        .map(|header| header.value.as_str())
}

fn decode(response: &RuntimeHttpResponse, steps: &[DecodeStep]) -> Result<JsonValue, String> {
    if !(200..300).contains(&response.status) {
        return Err(format!("the provider returned HTTP {}", response.status));
    }
    decode_body(response, steps)
}

fn decode_body(response: &RuntimeHttpResponse, steps: &[DecodeStep]) -> Result<JsonValue, String> {
    let mut value = match steps.first() {
        Some(DecodeStep::Status) => JsonValue::Object(JsonObject::from([(
            "status".to_owned(),
            JsonValue::Number(JsonNumber::from(u64::from(response.status))),
        )])),
        Some(DecodeStep::Text) => JsonValue::String(
            response
                .text()
                .map_err(|what| format!("the provider's answer can't be read as text: {what}"))?
                .into_owned(),
        ),
        Some(DecodeStep::AutoJson) => serde_json::from_str::<JsonValue>(
            &response
                .text()
                .map_err(|what| format!("the provider's answer is not JSON: {what}"))?,
        )
        .map_err(|_| "the provider response is not valid JSON".to_owned())?,
        _ => return Err("the decoder has no source".to_owned()),
    };
    for step in steps.iter().skip(1) {
        value = match step {
            DecodeStep::AutoJson | DecodeStep::Text | DecodeStep::Status => {
                return Err("a decoder source may only begin a decode chain".to_owned());
            }
            DecodeStep::Field { path } => at_path(&value, path)
                .cloned()
                .ok_or_else(|| format!("decoded field {path} is missing"))?,
            DecodeStep::ParseJson => {
                serde_json::from_str::<JsonValue>(value.as_str().ok_or("parse_json needs text")?)
                    .map_err(|_| "the provider text is not valid JSON".to_owned())?
            }
            DecodeStep::Project { fields } => {
                let projected = fields
                    .iter()
                    .map(|(field, path)| {
                        at_path(&value, path)
                            .cloned()
                            .map(|value| (field.clone(), value))
                            .ok_or_else(|| format!("decoded field {path} is missing"))
                    })
                    .collect::<Result<JsonObject, _>>()?;
                JsonValue::Object(projected)
            }
            DecodeStep::Each { path, fields } => each(value, path.as_deref(), fields)?,
            DecodeStep::RejectTrue { path } => {
                if at_path(&value, path).and_then(JsonValue::as_bool) == Some(true) {
                    return Err("the provider reported an operation error".to_owned());
                }
                value
            }
            DecodeStep::RejectPresent { path } => {
                if at_path(&value, path).is_some_and(|value| !matches!(value, JsonValue::Null)) {
                    return Err("the provider reported an operation error".to_owned());
                }
                value
            }
        };
    }
    Ok(value)
}

/// `value` with the value at `path` (or `value` itself) put in `fields`'
/// shape: a list item by item, an object as one item. A field an item
/// doesn't carry is left out of it.
fn each(
    mut value: JsonValue,
    path: Option<&str>,
    fields: &BTreeMap<String, runx_contracts::schema::NonEmptyString>,
) -> Result<JsonValue, String> {
    let list = match path {
        None => &mut value,
        Some(path) => path
            .split('.')
            .try_fold(&mut value, |current, segment| match current {
                JsonValue::Object(object) => object.get_mut(segment),
                _ => None,
            })
            .ok_or_else(|| format!("decoded field {path} is missing"))?,
    };
    let shaped = |item: &JsonValue| {
        JsonValue::Object(
            fields
                .iter()
                .filter_map(|(field, at)| {
                    at_path(item, at)
                        .filter(|found| !matches!(found, JsonValue::Null))
                        .map(|found| (field.clone(), found.clone()))
                })
                .collect(),
        )
    };
    match list {
        JsonValue::Array(items) => {
            for item in items.iter_mut() {
                *item = shaped(item);
            }
        }
        JsonValue::Object(_) => *list = shaped(list),
        _ => {
            return Err(format!(
                "decoded field {} is neither a list nor an object",
                path.unwrap_or("the answer")
            ));
        }
    }
    Ok(value)
}

fn scalar_string(value: &JsonValue) -> Option<String> {
    match value {
        JsonValue::String(value) if !value.is_empty() => Some(value.clone()),
        JsonValue::Number(value) => Some(value.to_string()),
        JsonValue::Bool(value) => Some(value.to_string()),
        _ => None,
    }
}

fn not_sent(reason: String) -> Unperformed {
    Unperformed::NotSent {
        code: "invalid_request",
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    mod paging_cases;

    fn response(status: u16, body: &str) -> RuntimeHttpResponse {
        RuntimeHttpResponse::new(status, body)
    }

    #[test]
    fn an_exact_negative_result_keeps_only_the_declared_fields() -> Result<(), String> {
        let spec: HttpImplementation = serde_json::from_value(serde_json::json!({
            "allowed_hosts": ["api.example.test"],
            "requests": [{"http_method": "POST", "url": "https://api.example.test/match"}],
            "result_on": {"status": 400, "fields": {"error": true, "error_code": "NO_MATCH"}},
            "decode": [{"op": "auto_json"}, {"op": "reject_true", "path": "error"}]
        }))
        .map_err(|error| error.to_string())?;
        let arguments = JsonValue::Object(JsonObject::new());
        let parameters = JsonObject::new();
        let env = BTreeMap::new();
        let call = AdmittedCall::for_tests(
            &arguments,
            &parameters,
            &env,
            runx_contracts::connector::OperationAccess::Read,
        );
        let driver = Http::new(Egress::Direct(&Pages), &call, &spec);
        let matching = r#"{"error":true,"error_code":"NO_MATCH","extra":"discarded"}"#;
        assert_eq!(
            driver
                .answered(&response(400, matching))
                .map_err(Unperformed::reason)?,
            JsonValue::Object(
                spec.result_on
                    .as_ref()
                    .ok_or("missing result rule")?
                    .fields
                    .clone()
            )
        );
        assert!(matches!(
            driver.answered(&response(
                400,
                r#"{"error":true,"error_code":"INVALID_API_KEY"}"#
            )),
            Err(Unperformed::Refused { .. })
        ));
        assert!(matches!(
            driver.answered(&response(500, matching)),
            Err(Unperformed::MaybeSent { .. })
        ));
        assert!(matches!(
            driver.answered(&response(429, matching)),
            Err(Unperformed::Halted {
                code: "rate_limited",
                ..
            })
        ));
        Ok(())
    }

    #[test]
    fn an_empty_write_and_a_json_readback_decode_independently() -> Result<(), String> {
        let write = decode(&response(204, ""), &[DecodeStep::Status])?;
        let observed = decode(
            &response(200, r#"{"id":"resource-1"}"#),
            &[DecodeStep::AutoJson],
        )?;
        assert_eq!(
            at_path(&write, "status"),
            Some(&JsonValue::Number(JsonNumber::from(204_u64)))
        );
        assert_eq!(
            at_path(&observed, "id"),
            Some(&JsonValue::String("resource-1".to_owned()))
        );
        Ok(())
    }

    #[test]
    fn failures_and_errors_inside_a_success_status_refuse() {
        assert!(decode(&response(500, "{}"), &[DecodeStep::AutoJson]).is_err());
        assert!(
            decode(
                &response(200, r#"{"error":true}"#),
                &[
                    DecodeStep::AutoJson,
                    DecodeStep::RejectTrue {
                        path: "error".to_owned().into()
                    }
                ]
            )
            .is_err()
        );
    }

    #[test]
    fn each_puts_a_list_in_a_slots_shape_leaving_out_what_an_item_lacks() -> Result<(), String> {
        let fields = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(field, path)| ((*field).to_owned(), (*path).to_owned().into()))
                .collect::<BTreeMap<_, _>>()
        };
        let exa = [
            DecodeStep::AutoJson,
            DecodeStep::Each {
                path: Some("results".to_owned().into()),
                fields: fields(&[
                    ("url", "url"),
                    ("title", "title"),
                    ("published_at", "publishedDate"),
                ]),
            },
            DecodeStep::Each {
                path: None,
                fields: fields(&[
                    ("request_id", "requestId"),
                    ("reported_cost_usd", "costDollars.total"),
                    ("results", "results"),
                ]),
            },
        ];
        let decoded = decode(
            &response(
                200,
                r#"{"requestId":"r-1","costDollars":{"total":0.005},"results":[{"url":"https://a.test","title":"A","publishedDate":"2026-01-01","extra":1},{"url":"https://b.test","title":"B","publishedDate":null}]}"#,
            ),
            &exa,
        )?;
        assert_eq!(
            decoded,
            serde_json::from_str::<JsonValue>(
                r#"{"request_id":"r-1","reported_cost_usd":0.005,"results":[{"url":"https://a.test","title":"A","published_at":"2026-01-01"},{"url":"https://b.test","title":"B"}]}"#
            )
            .map_err(|error| error.to_string())?
        );
        // A provider's optional field stays optional.
        assert_eq!(
            decode(&response(200, r#"{"results":[]}"#), &exa)?,
            serde_json::from_str::<JsonValue>(r#"{"results":[]}"#)
                .map_err(|error| error.to_string())?
        );
        assert!(
            decode(
                &response(200, r#"{"results":"none"}"#),
                &[
                    DecodeStep::AutoJson,
                    DecodeStep::Each {
                        path: Some("results".to_owned().into()),
                        fields: fields(&[("url", "url")]),
                    },
                ],
            )
            .is_err(),
            "an answer that isn't a list or an object is refused, never read as empty"
        );
        Ok(())
    }

    const CONNECT_BASE_URL: &str = "https://connect.example.test";

    /// runx Connect, as far as opening a session asks of it.
    struct ConnectSession;

    impl RuntimeHttpTransport for ConnectSession {
        fn send(
            &self,
            request: RuntimeHttpRequest,
        ) -> Result<RuntimeHttpResponse, crate::http::RuntimeHttpError> {
            Ok(if request.url == format!("{CONNECT_BASE_URL}/v1/me") {
                response(
                    200,
                    r#"{"status":"success","principal":{"principal_id":"operator-1"}}"#,
                )
            } else {
                response(404, r#"{"message":"Not Found"}"#)
            })
        }
    }

    struct Items;

    struct LostReply {
        answer: RuntimeHttpResponse,
        reads: std::sync::atomic::AtomicUsize,
    }

    impl RuntimeHttpTransport for LostReply {
        fn send(
            &self,
            request: RuntimeHttpRequest,
        ) -> Result<RuntimeHttpResponse, crate::http::RuntimeHttpError> {
            match request.method {
                HttpMethod::Post => Err(crate::http::RuntimeHttpError::TimedOut),
                HttpMethod::Get => {
                    self.reads
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    assert_eq!(request.url, "https://api.example.test/receipts/receipt-1");
                    Ok(self.answer.clone())
                }
                _ => panic!("unexpected request"),
            }
        }
    }

    #[test]
    fn a_lost_http_reply_can_be_read_back_by_its_original_key() -> Result<(), String> {
        let spec: HttpImplementation = serde_json::from_value(serde_json::json!({
            "allowed_hosts": ["api.example.test"],
            "requests": [{
                "id": "submit", "http_method": "POST", "url": "https://api.example.test/receipts"
            }],
            "readbacks": [{
                "by_key": true,
                "request": {
                    "id": "read", "http_method": "GET",
                    "url": {"$concat": ["https://api.example.test/receipts/", {"$argument": "/receipt"}]}
                },
                "matches": [
                    {"expected": {"source": "argument", "path": "run"}, "observed": "run"},
                    {"expected": {"source": "argument", "path": "receipt"}, "observed": "receipt"}
                ]
            }]
        })).map_err(|error| error.to_string())?;
        let arguments =
            serde_json::from_value(serde_json::json!({"run": "run-1", "receipt": "receipt-1"}))
                .map_err(|error| error.to_string())?;
        let (parameters, env) = (JsonObject::new(), BTreeMap::new());
        let call = AdmittedCall::for_tests(
            &arguments,
            &parameters,
            &env,
            runx_contracts::connector::OperationAccess::Mutate,
        );
        let transport = LostReply {
            answer: response(200, r#"{"run":"run-1","receipt":"receipt-1"}"#),
            reads: 0.into(),
        };
        let driver = Http::new(Egress::Direct(&transport), &call, &spec);
        assert!(matches!(
            driver.perform(None),
            Err(Unperformed::MaybeSent { .. })
        ));
        let recovered = driver
            .lookup()
            .map_err(Unconfirmed::reason)?
            .ok_or("missing receipt")?;
        let confirmed = driver
            .check(
                Check::Readback {
                    readback: 0,
                    item: None,
                },
                &recovered.value,
            )
            .map_err(Unconfirmed::reason)?;
        assert_eq!(confirmed.value, recovered.value);
        assert_eq!(confirmed.evidence.len(), 1);
        assert_eq!(
            transport.reads.load(std::sync::atomic::Ordering::Relaxed),
            1
        );

        let wrong = LostReply {
            answer: response(200, r#"{"run":"other-run","receipt":"receipt-1"}"#),
            reads: 0.into(),
        };
        let driver = Http::new(Egress::Direct(&wrong), &call, &spec);
        assert!(matches!(driver.lookup(), Err(Unconfirmed::Contradicted(_))));
        let missing = LostReply {
            answer: response(404, "{}"),
            reads: 0.into(),
        };
        let driver = Http::new(Egress::Direct(&missing), &call, &spec);
        assert!(driver.lookup().map_err(Unconfirmed::reason)?.is_none());
        Ok(())
    }

    impl RuntimeHttpTransport for Items {
        fn send(
            &self,
            request: RuntimeHttpRequest,
        ) -> Result<RuntimeHttpResponse, crate::http::RuntimeHttpError> {
            Ok(match (request.method, request.url.as_str()) {
                (HttpMethod::Patch, "https://api.example.test/items/1")
                | (HttpMethod::Get, "https://api.example.test/items/1") => {
                    response(200, r#"{"id":"1","title":"first"}"#)
                }
                _ => response(404, r#"{"message":"Not Found"}"#),
            })
        }
    }

    #[test]
    fn a_repeated_write_sends_each_item_and_reads_each_back() -> Result<(), String> {
        let spec: HttpImplementation = serde_json::from_value(serde_json::json!({
            "allowed_hosts": ["api.example.test"],
            "requests": [{
                "id": "update",
                "each": {"$argument": "/updates"},
                "http_method": "PATCH",
                "url": {"$concat": ["https://api.example.test/items/", {"$item": "/id"}]},
                "body": {"$item": "/patch"}
            }],
            "readbacks": [{
                "request": {
                    "id": "read",
                    "http_method": "GET",
                    "url": {"$concat": ["https://api.example.test/items/", {"$item": "/id"}]}
                },
                "matches": [{"expected": {"source": "item", "path": "patch.title"}, "observed": "title"}]
            }],
            "decode": [{"op": "auto_json"}],
            "result_paths": {"items": "acknowledgement"}
        }))
        .map_err(|error| error.to_string())?;
        let arguments = serde_json::from_value::<JsonValue>(serde_json::json!({
            "updates": [
                {"id": "1", "patch": {"title": "first"}},
                {"id": "2", "patch": {"title": "second"}}
            ]
        }))
        .map_err(|error| error.to_string())?;
        let (parameters, env) = (JsonObject::new(), BTreeMap::new());
        let call = AdmittedCall::for_tests(
            &arguments,
            &parameters,
            &env,
            runx_contracts::connector::OperationAccess::Mutate,
        );
        let driver = Http::new(Egress::Direct(&Items), &call, &spec);

        assert_eq!(driver.items()?.map(|items| items.len()), Some(2));
        let applied = driver.perform(Some(0)).map_err(Unperformed::reason)?;
        assert!(matches!(
            driver.perform(Some(1)),
            Err(Unperformed::Refused {
                code: "provider_rejected",
                ..
            })
        ));
        let read = driver
            .check(
                Check::Readback {
                    readback: 0,
                    item: Some(0),
                },
                &applied.value,
            )
            .map_err(Unconfirmed::reason)?;
        assert_eq!(
            at_path(&read.value, "title"),
            Some(&JsonValue::String("first".to_owned()))
        );
        Ok(())
    }

    /// An account at `/me` whose posts come two to a page, the third page
    /// rate limited until 1800000000.
    struct Pages;

    impl RuntimeHttpTransport for Pages {
        fn send(
            &self,
            request: RuntimeHttpRequest,
        ) -> Result<RuntimeHttpResponse, crate::http::RuntimeHttpError> {
            let mut answer = match request.url.as_str() {
                "https://api.example.test/me" => response(200, r#"{"data":{"id":"42"}}"#),
                "https://api.example.test/users/42/posts?size=2" => {
                    response(200, r#"{"data":[1,2],"meta":{"next":"c2"}}"#)
                }
                "https://api.example.test/users/42/posts?cursor=c2&size=2" => {
                    response(200, r#"{"data":[3,4],"meta":{"next":"c3"}}"#)
                }
                "https://api.example.test/users/42/posts?cursor=c3&size=2" => {
                    response(429, r#"{"title":"Too Many Requests"}"#)
                }
                _ => response(404, "{}"),
            };
            answer.headers.push(RuntimeHttpHeader::new(
                "X-Rate-Reset",
                "1800000000".to_owned(),
            ));
            Ok(answer)
        }
    }

    fn paged_spec() -> Result<HttpImplementation, String> {
        serde_json::from_value(serde_json::json!({
            "allowed_hosts": ["api.example.test"],
            "requests": [
                {"id": "me", "http_method": "GET", "url": "https://api.example.test/me"},
                {
                    "id": "posts",
                    "http_method": "GET",
                    "url": {"$concat": ["https://api.example.test/users/", {"$response": "me.json.data.id"}, "/posts"]},
                    "query": {"size": 2, "cursor": {"$argument": "/cursor"}},
                    "pages": {"items": "data", "limit": {"$argument": "/limit"}, "next": {"cursor": "meta.next", "param": "cursor"}}
                }
            ],
            "decode": [{"op": "auto_json"}],
            "result_paths": {"posts": "acknowledgement.1.items"},
            "rate_limit": {"reset_header": "x-rate-reset"}
        }))
        .map_err(|error| error.to_string())
    }

    #[test]
    fn a_paged_read_renders_from_earlier_answers_and_stops_at_its_limit() -> Result<(), String> {
        let spec = paged_spec()?;
        let arguments = serde_json::from_value::<JsonValue>(serde_json::json!({"limit": 3}))
            .map_err(|error| error.to_string())?;
        let (parameters, env) = (JsonObject::new(), BTreeMap::new());
        let call = AdmittedCall::for_tests(
            &arguments,
            &parameters,
            &env,
            runx_contracts::connector::OperationAccess::Read,
        );
        let read = Http::new(Egress::Direct(&Pages), &call, &spec)
            .perform(None)
            .map_err(Unperformed::reason)?;
        let expected = serde_json::from_value::<JsonValue>(serde_json::json!({
            "items": [1, 2, 3, 4],
            "next": "c3"
        }))
        .map_err(|error| error.to_string())?;
        assert_eq!(at_path(&read.value, "1"), Some(&expected));
        assert_eq!(read.evidence.len(), 3, "the account and two pages");
        Ok(())
    }

    /// A provider whose every page names a new cursor.
    struct EndlessFeed;

    impl RuntimeHttpTransport for EndlessFeed {
        fn send(
            &self,
            request: RuntimeHttpRequest,
        ) -> Result<RuntimeHttpResponse, crate::http::RuntimeHttpError> {
            if request.url == "https://api.example.test/me" {
                return Ok(response(200, r#"{"data":{"id":"42"}}"#));
            }
            let page = request
                .url
                .split_once("cursor=c")
                .and_then(|(_, rest)| rest.split('&').next())
                .and_then(|page| page.parse::<u64>().ok())
                .unwrap_or(0);
            Ok(response(
                200,
                &format!(r#"{{"data":[{page}],"meta":{{"next":"c{}"}}}}"#, page + 1),
            ))
        }
    }

    #[test]
    fn a_paged_read_without_a_limit_stops_at_its_ceiling() -> Result<(), String> {
        let spec = paged_spec()?;
        let arguments = JsonValue::Object(JsonObject::new());
        let (parameters, env) = (JsonObject::new(), BTreeMap::new());
        let call = AdmittedCall::for_tests(
            &arguments,
            &parameters,
            &env,
            runx_contracts::connector::OperationAccess::Read,
        );
        let read = Http::new(Egress::Direct(&EndlessFeed), &call, &spec)
            .perform(None)
            .map_err(Unperformed::reason)?;
        assert_eq!(read.evidence.len(), 1 + super::MAX_PAGES);
        let page = at_path(&read.value, "1").ok_or("the paged read returned nothing")?;
        assert_eq!(
            at_path(page, "next"),
            Some(&JsonValue::String(format!("c{}", super::MAX_PAGES))),
            "the read hands back where it stopped"
        );
        Ok(())
    }

    #[test]
    fn a_request_that_sends_no_query_parameter_has_no_query() -> Result<(), String> {
        // Its only parameter is an argument the call does not carry, so the
        // request goes to the bare URL, not one ending in `?`.
        let spec: HttpImplementation = serde_json::from_value(serde_json::json!({
            "allowed_hosts": ["api.example.test"],
            "requests": [{
                "id": "me",
                "http_method": "GET",
                "url": "https://api.example.test/me",
                "query": {"state": {"$argument": "/state"}}
            }],
            "decode": [{"op": "auto_json"}],
            "result_paths": {"me": "acknowledgement"}
        }))
        .map_err(|error| error.to_string())?;
        let arguments = JsonValue::Object(JsonObject::new());
        let (parameters, env) = (JsonObject::new(), BTreeMap::new());
        let call = AdmittedCall::for_tests(
            &arguments,
            &parameters,
            &env,
            runx_contracts::connector::OperationAccess::Read,
        );
        let read = Http::new(Egress::Direct(&Pages), &call, &spec)
            .perform(None)
            .map_err(Unperformed::reason)?;
        assert_eq!(read.evidence.len(), 1);
        Ok(())
    }

    #[test]
    fn a_rate_limit_halts_the_caller_until_the_time_the_provider_names() -> Result<(), String> {
        let spec = paged_spec()?;
        let arguments = JsonValue::Object(JsonObject::new());
        let (parameters, env) = (JsonObject::new(), BTreeMap::new());
        let call = AdmittedCall::for_tests(
            &arguments,
            &parameters,
            &env,
            runx_contracts::connector::OperationAccess::Read,
        );
        match Http::new(Egress::Direct(&Pages), &call, &spec).perform(None) {
            Err(Unperformed::Halted {
                code: "rate_limited",
                retry_at: Some(retry_at),
                partial: true,
                ..
            }) => assert_eq!(retry_at, "2027-01-15T08:00:00Z"),
            Err(other) => return Err(format!("expected a rate limit, got {other:?}")),
            Ok(_) => return Err("expected a rate limit, got an answer".to_owned()),
        }
        Ok(())
    }

    #[test]
    fn the_instances_credential_picks_how_a_request_authenticates() -> Result<(), String> {
        let spec: HttpImplementation = serde_json::from_value(serde_json::json!({
            "allowed_hosts": ["api.example.test"],
            "auth": {"app": {"type": "bearer"}, "key": {"type": "header", "name": "authorization", "field": "api_key"}, "user": {"type": "oauth1"}},
            "requests": [{"id": "me", "http_method": "GET", "url": "https://api.example.test/me"}],
            "decode": [{"op": "auto_json"}],
            "result_paths": {"me": "acknowledgement"}
        }))
        .map_err(|error| error.to_string())?;
        let arguments = JsonValue::Object(JsonObject::new());
        let (parameters, env) = (JsonObject::new(), BTreeMap::new());
        let authorization = |name: &str, fields: &[(&str, &str)]| -> Result<String, String> {
            let secret = crate::kernel::operation::credentials::CredentialSecret::new(
                runx_contracts::connector::CredentialName::new(name).ok_or("a credential name")?,
                fields
                    .iter()
                    .map(|(field, value)| ((*field).to_owned(), (*value).to_owned()))
                    .collect(),
            );
            let mut call = AdmittedCall::for_tests(
                &arguments,
                &parameters,
                &env,
                runx_contracts::connector::OperationAccess::Read,
            );
            call.credential = Some(&secret);
            let request = Http::new(Egress::Direct(&Pages), &call, &spec).render(
                &spec.requests.as_slice()[0],
                None,
                None,
                None,
            )?;
            request
                .headers
                .into_iter()
                .find(|header| header.name == "authorization")
                .map(|header| header.value)
                .ok_or_else(|| "no authorization".to_owned())
        };
        assert_eq!(authorization("app", &[("token", "t-1")])?, "Bearer t-1");
        assert_eq!(authorization("key", &[("api_key", "k-1")])?, "k-1");
        assert!(authorization("key", &[("wrong_field", "k-1")]).is_err());
        assert!(
            authorization(
                "user",
                &[
                    ("consumer_key", "ck"),
                    ("consumer_secret", "cs"),
                    ("access_token", "at"),
                    ("access_secret", "as"),
                ]
            )?
            .starts_with("OAuth ")
        );
        assert!(authorization("other", &[("token", "t-1")]).is_err());
        Ok(())
    }

    #[test]
    fn a_body_credential_is_placed_at_its_pointer_and_nowhere_else() -> Result<(), String> {
        let spec: HttpImplementation = serde_json::from_value(serde_json::json!({
            "allowed_hosts": ["api.indexnow.test"],
            "auth": {"site": {"type": "body", "field": "key", "pointer": "/key"}},
            "requests": [{"id": "submit", "http_method": "POST", "url": "https://api.indexnow.test/indexnow",
                "body": {"host": "example.test", "urlList": {"$argument": "/urls"}}}],
            "decode": [{"op": "auto_json"}],
            "result_paths": {"submit": "acknowledgement"}
        }))
        .map_err(|error| error.to_string())?;
        let arguments: JsonValue =
            serde_json::from_value(serde_json::json!({"urls": ["https://example.test/a"]}))
                .map_err(|error| error.to_string())?;
        let (parameters, env) = (JsonObject::new(), BTreeMap::new());
        let secret = crate::kernel::operation::credentials::CredentialSecret::new(
            runx_contracts::connector::CredentialName::new("site").ok_or("a credential name")?,
            [("key".to_owned(), "site-key-1".to_owned())]
                .into_iter()
                .collect(),
        );
        let mut call = AdmittedCall::for_tests(
            &arguments,
            &parameters,
            &env,
            runx_contracts::connector::OperationAccess::Mutate,
        );
        call.credential = Some(&secret);
        let request = Http::new(Egress::Direct(&Pages), &call, &spec).render(
            &spec.requests.as_slice()[0],
            None,
            None,
            None,
        )?;
        let body: serde_json::Value = serde_json::from_str(request.body_text().ok_or("a body")?)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            body,
            serde_json::json!({"host": "example.test", "key": "site-key-1", "urlList": ["https://example.test/a"]})
        );
        assert!(
            request
                .headers
                .iter()
                .all(|header| !header.value.contains("site-key-1"))
        );
        Ok(())
    }

    /// The declared-request cases runx Connect's renderer answers too
    /// (`packages/contracts/src/connector.test.ts`), as the kernel renders
    /// each request and as Connect does.
    #[test]
    fn declared_requests_render_as_the_shared_cases_expect() -> Result<(), String> {
        let corpus: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../fixtures/contracts/connector-request/cases.json"
        ))
        .map_err(|error| error.to_string())?;
        let spec: HttpImplementation =
            serde_json::from_value(corpus["http"].clone()).map_err(|error| error.to_string())?;
        let env = BTreeMap::new();
        let connect_env = BTreeMap::from([
            (
                crate::HOSTED_API_BASE_URL_ENV.to_owned(),
                CONNECT_BASE_URL.to_owned(),
            ),
            (
                crate::HOSTED_API_TOKEN_ENV.to_owned(),
                "rxk_test".to_owned(),
            ),
        ]);
        let session = crate::kernel::operation::hosted::HostedClient::with_transport(
            std::sync::Arc::new(ConnectSession),
        )
        .session(&connect_env, std::path::Path::new("/"))?;
        let binding = crate::kernel::connectors::fixture_scope()
            .connector("fixture/chat")
            .map_err(|error| error.to_string())?
            .binding();
        for case in corpus["cases"].as_array().ok_or("cases")? {
            let name = case["name"].as_str().ok_or("name")?;
            let decode = |field: &str, default: serde_json::Value| {
                serde_json::from_value::<JsonValue>(case.get(field).cloned().unwrap_or(default))
                    .map_err(|error| error.to_string())
            };
            let arguments = decode("arguments", serde_json::json!({}))?;
            let JsonValue::Object(parameters) = decode("parameters", serde_json::json!({}))? else {
                return Err(format!("{name}: parameters must be an object"));
            };
            let responses = case
                .get("responses")
                .map(|responses| {
                    serde_json::from_value::<BTreeMap<String, JsonObject>>(responses.clone())
                })
                .transpose()
                .map_err(|error| error.to_string())?;
            let call = AdmittedCall::for_tests(
                &arguments,
                &parameters,
                &env,
                runx_contracts::connector::OperationAccess::Mutate,
            );
            let driver = Http::new(Egress::Direct(&Items), &call, &spec);
            let request = spec
                .requests
                .iter()
                .chain(spec.readbacks.iter().map(|readback| &readback.request))
                .find(|request| Some(request.id.as_str()) == case["request"].as_str())
                .ok_or_else(|| format!("{name}: no such request"))?;
            let rendered = (|| {
                // A readback of a repeated write binds the write's item.
                let each = request
                    .each
                    .as_ref()
                    .or_else(|| spec.requests.iter().find_map(|write| write.each.as_ref()));
                let item = match (case["item"].as_u64(), each) {
                    (Some(index), Some(each)) => match each.render(&driver.inputs(None, None)) {
                        Ok(JsonValue::Array(items)) => Some(
                            usize::try_from(index)
                                .ok()
                                .and_then(|index| items.get(index).cloned())
                                .ok_or("no such item")?,
                        ),
                        _ => return Err("each must render to an array".to_owned()),
                    },
                    _ => None,
                };
                driver.render(request, item.as_ref(), responses.as_ref(), None)
            })();
            // As runx Connect renders it, from the same call its renderer's
            // shared-case test makes.
            let declared = render_declared(
                &spec,
                &DeclaredCall {
                    request: case["request"].as_str().ok_or("request")?,
                    arguments: &arguments,
                    parameters: Some(&parameters),
                    idempotency_key: corpus["idempotency_key"].as_str(),
                    purchase_id: case["purchase_id"].as_str(),
                    item: case["item"]
                        .as_u64()
                        .map(|item| usize::try_from(item).map_err(|error| error.to_string()))
                        .transpose()?,
                    responses: responses.as_ref(),
                },
            );
            if case["error"].as_bool() == Some(true) {
                assert!(rendered.is_err(), "{name}: expected a refusal");
                assert!(declared.is_err(), "{name}: expected Connect to refuse");
                continue;
            }
            let expected = &case["expected"];
            let assert_expected = |rendered: &RuntimeHttpRequest, by: &str| {
                let headers = rendered
                    .headers
                    .iter()
                    .map(|header| {
                        (
                            header.name.clone(),
                            serde_json::Value::from(header.value.clone()),
                        )
                    })
                    .collect::<serde_json::Map<_, _>>();
                let body = rendered
                    .body_text()
                    .map(|body| {
                        if rendered.headers.iter().any(|header| {
                            header.name.eq_ignore_ascii_case("content-type")
                                && header.value == "application/x-www-form-urlencoded"
                        }) {
                            Ok(serde_json::Value::String(body.to_owned()))
                        } else {
                            serde_json::from_str::<serde_json::Value>(body)
                        }
                    })
                    .transpose()
                    .map_err(|error| error.to_string())?;
                assert_eq!(rendered.method.as_str(), expected["method"], "{name} {by}");
                assert_eq!(rendered.url, expected["url"], "{name} {by}");
                assert_eq!(
                    serde_json::Value::Object(headers),
                    expected["headers"],
                    "{name} {by}"
                );
                assert_eq!(body.as_ref(), expected.get("body"), "{name} {by}");
                Ok::<_, String>(())
            };
            assert_expected(
                &declared.map_err(|error| format!("{name}: as Connect renders it: {error}"))?,
                "as Connect renders it",
            )?;
            // Only runx Connect supplies the purchase; the kernel never
            // holds it, so a request that sends it never renders to send
            // directly. Through Connect the kernel's rendering checks it, with
            // a stand-in Connect replaces.
            if case.get("purchase_id").is_some() {
                assert!(rendered.is_err(), "{name}: the kernel holds no purchase");
                let gateway = Gateway {
                    connector_binding: &binding,
                    session: &session,
                    authority: crate::provider_operations::ProviderAuthority::Grant("grant_sales"),
                    operation: "sale.create",
                    operation_digest: "sha256:operation",
                    implementation_digest: "sha256:implementation",
                    input: &JsonObject::new(),
                    idempotency_key: None,
                };
                let checked = Http::new(Egress::Connect(&gateway), &call, &spec)
                    .render(request, None, responses.as_ref(), None)
                    .map_err(|error| format!("{name}: through Connect: {error}"))?;
                let body = checked
                    .body_text()
                    .map(serde_json::from_str::<serde_json::Value>)
                    .transpose()
                    .map_err(|error| error.to_string())?;
                let expected = serde_json::to_string(&case["expected"]["body"])
                    .map_err(|error| error.to_string())?
                    .replace(
                        &case["purchase_id"].to_string(),
                        &serde_json::Value::from(CONNECT_PURCHASE).to_string(),
                    );
                assert_eq!(
                    body,
                    Some(serde_json::from_str(&expected).map_err(|error| error.to_string())?),
                    "{name}"
                );
                continue;
            }
            assert_expected(
                &rendered.map_err(|error| format!("{name}: {error}"))?,
                "as the kernel renders it",
            )?;
        }
        Ok(())
    }

    /// The decode chains, case by case.
    #[test]
    fn decode_chains_answer_as_their_cases_expect() -> Result<(), String> {
        let corpus: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../fixtures/contracts/connector-request/decode.json"
        ))
        .map_err(|error| error.to_string())?;
        for case in corpus["cases"].as_array().ok_or("cases")? {
            let name = case["name"].as_str().ok_or("name")?;
            let steps: Vec<DecodeStep> =
                serde_json::from_value(case["steps"].clone()).map_err(|error| error.to_string())?;
            let status = u16::try_from(case["status"].as_u64().ok_or("status")?)
                .map_err(|error| error.to_string())?;
            let decoded = decode(
                &response(status, case["body"].as_str().ok_or("body")?),
                &steps,
            );
            if case["error"].as_bool() == Some(true) {
                assert!(decoded.is_err(), "{name}: expected a refusal");
                continue;
            }
            let decoded = decoded.map_err(|error| format!("{name}: {error}"))?;
            let expected: JsonValue = serde_json::from_value(case["expected"].clone())
                .map_err(|error| error.to_string())?;
            assert_eq!(decoded, expected, "{name}");
        }
        Ok(())
    }
}
