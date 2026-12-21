//! Browser sign-in for a served home, with OIDC identity and home-owned access.

mod provider;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use http::{HeaderMap, Method, StatusCode, Uri};
use oauth2::ClientSecret;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Semaphore;
use url::Url;

use self::provider::{Identity, Pending, Provider};
use super::handler::{Body, empty_response, error_response, header, json_response, mint};
use super::{Client, digest, read, seal, write};
use crate::WorkspaceEnv;
use crate::time::{iso8601_from_unix_millis, wall_millis};

const SIGN_IN: &str = "RUNX_BROWSER_SIGN_IN";
const PENDING_COOKIE: &str = "__Host-runx_oidc";
const LOGIN_COOKIE: &str = "__Host-runx_login";
const LOGIN: &str = "/link/sign-in";
const CALLBACK: &str = "/link/sign-in/callback";
const ADMIN: &str = "/link/sign-in/admin";
const ADMIN_SCOPE: &str = "runx.browser.superadmin";
const PROOF_FOR: i64 = 60;
pub(super) const BROWSER_CLIENT: &str = "browser_client";
const LOGIN_MOST: usize = 256;
const PENDING_MOST: usize = 128;
const FRESH_FOR: i64 = 300;
const FLOW_FOR: i64 = 300;
const SESSION_FOR: i64 = 28_800;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    issuer: String,
    client_id: String,
    client_secret_env: Option<String>,
    public_origin: Url,
    label: String,
    #[serde(default)]
    additional_origins: Vec<Url>,
    #[serde(default)]
    additional_scopes: Vec<String>,
    staff_claim: Option<Claim>,
    admin_claim: Option<Claim>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    key: String,
    value: String,
}

impl Claim {
    fn matches(&self, identity: &Identity) -> bool {
        identity.claims.get(&self.key).is_some_and(|claim| {
            claim.as_str() == Some(self.value.as_str())
                || claim.as_array().is_some_and(|values| {
                    values
                        .iter()
                        .any(|value| value.as_str() == Some(self.value.as_str()))
                })
        })
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grants {
    issuer: String,
    #[serde(default)]
    staff: BTreeSet<String>,
    #[serde(default)]
    superadmins: BTreeSet<String>,
    #[serde(default)]
    revoked: BTreeSet<String>,
}

#[derive(PartialEq, Eq)]
pub(super) enum Role {
    Staff,
    Superadmin,
}

#[derive(Clone, Deserialize, Serialize)]
struct Login {
    binding: String,
    subject: String,
    #[serde(default)]
    flow: Option<String>,
    expires: i64,
    authenticated: Option<i64>,
    staff_claim: bool,
    admin_claim: bool,
    client: Option<Client>,
}

impl Grants {
    fn role(&self, login: &Login) -> Option<Role> {
        if self.revoked.contains(&login.subject)
            || !(login.staff_claim || self.staff.contains(&login.subject))
        {
            return None;
        }
        if login.admin_claim && self.superadmins.contains(&login.subject) {
            return Some(Role::Superadmin);
        }
        Some(Role::Staff)
    }
}

struct Flow {
    state: String,
    expires: i64,
    destination: String,
    pending: Option<Pending>,
    previous: Option<String>,
    step_up: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enrollment {
    key: String,
    previous: Option<String>,
}

pub(super) struct SignIn {
    bound: super::Link,
    issuer: String,
    origin: String,
    label: String,
    binding: String,
    staff_claim: Option<Claim>,
    admin_claim: Option<Claim>,
    provider: Provider,
    grants: PathBuf,
    saved: PathBuf,
    flows: Mutex<BTreeMap<String, Flow>>,
    logins: Mutex<BTreeMap<String, Login>>,
    starts: Semaphore,
    exchanges: Semaphore,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now() -> i64 {
    wall_millis().div_euclid(1000)
}

impl SignIn {
    #[expect(
        clippy::disallowed_methods,
        reason = "Only the service process can configure browser sign-in."
    )]
    pub fn configured() -> bool {
        std::env::var_os(SIGN_IN).is_some()
    }

    pub fn forget(home: &WorkspaceEnv) -> Result<(), String> {
        super::remove(&home.paths().home().join("browser-sessions.json"))
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "The service process owns browser identity and secrets. Workspace dotenv values cannot configure this boundary."
    )]
    pub fn open(home: &WorkspaceEnv, link: &super::Link) -> Result<Option<Self>, String> {
        let file = match std::env::var(SIGN_IN) {
            Ok(file) => file,
            Err(std::env::VarError::NotPresent) => return Ok(None),
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err(format!("{SIGN_IN} is not valid Unicode."));
            }
        };
        let file = PathBuf::from(file);
        if !file.is_absolute() {
            return Err(format!(
                "{SIGN_IN} must name an absolute private configuration path."
            ));
        }
        let config: Config = read(&file)?.ok_or("The sign-in configuration is missing.")?;
        if config.label.trim().is_empty() || config.label.len() > 80 || config.client_id.is_empty()
        {
            return Err("Sign-in needs a label and client ID.".to_owned());
        }
        if config.additional_scopes.iter().any(|scope| {
            scope.is_empty()
                || scope == "openid"
                || !scope
                    .bytes()
                    .all(|byte| matches!(byte, b'!' | b'#'..=b'[' | b']'..=b'~'))
        }) {
            return Err("Each additional sign-in scope must be a single OAuth scope.".to_owned());
        }
        let issuer_url =
            Url::parse(&config.issuer).map_err(|_| "The configured identity issuer is invalid.")?;
        if issuer_url.query().is_some() {
            return Err("The configured issuer must have no query.".to_owned());
        }
        https(&issuer_url)?;
        let issuer = config.issuer.clone();
        let origin = exact_origin(&config.public_origin)?;
        let mut origins = vec![issuer_url.origin().ascii_serialization()];
        for extra in &config.additional_origins {
            origins.push(exact_origin(extra)?);
        }
        Provider::check(&origins, &issuer_url)?;
        let client_secret = config
            .client_secret_env
            .as_ref()
            .map(|key| {
                std::env::var(key)
                    .ok()
                    .filter(|value| !value.is_empty())
                    .map(ClientSecret::new)
                    .ok_or_else(|| "The configured identity client secret is missing.".to_owned())
            })
            .transpose()?;
        let grants = home.paths().home().join("browser-access.json");
        let saved = home.paths().home().join("browser-sessions.json");
        let claim_bytes =
            |claim: Option<&Claim>| claim.map(|claim| [claim.key.clone(), claim.value.clone()]);
        let binding = digest(
            &json!([
                link.home,
                issuer,
                origin,
                config.client_id,
                claim_bytes(config.staff_claim.as_ref()),
                claim_bytes(config.admin_claim.as_ref()),
                config.additional_scopes
            ])
            .to_string(),
        );
        Ok(Some(Self {
            bound: link.clone(),
            issuer,
            origin: origin.clone(),
            label: config.label,
            binding,
            staff_claim: config.staff_claim,
            admin_claim: config.admin_claim,
            provider: Provider {
                issuer: config.issuer,
                send: Provider::guarded(&origins),
                origins,
                client_id: config.client_id,
                client_secret,
                additional_scopes: config.additional_scopes,
                callback: format!("{origin}{CALLBACK}"),
            },
            grants,
            logins: Mutex::new(read(&saved)?.unwrap_or_default()),
            saved,
            flows: Mutex::default(),
            starts: Semaphore::new(4),
            exchanges: Semaphore::new(4),
        }))
    }

    pub fn validate_grants(&self) -> Result<(), String> {
        self.grants().map(|_| ())
    }

    fn still_linked(&self) -> bool {
        matches!(read::<super::Link>(&self.saved.with_file_name("link.json")), Ok(Some(link)) if link.same(&self.bound) && matches!(link.carried,super::Carried::Served{..}))
    }

    fn grants(&self) -> Result<Grants, String> {
        let grants: Grants =
            read(&self.grants)?.ok_or("Browser access has not been configured.")?;
        if grants.issuer != self.issuer {
            return Err("The browser access policy belongs to a different issuer.".to_owned());
        }
        Ok(grants)
    }

    fn admission(&self, ticket: &str) -> Option<(Login, Role)> {
        if !self.still_linked() {
            return None;
        }
        let login = lock(&self.logins).get(ticket)?.clone();
        if login.binding != self.binding || login.expires <= now() {
            return None;
        }
        let role = self.grants().ok()?.role(&login)?;
        Some((login, role))
    }

    pub fn ticket(headers: &HeaderMap) -> Option<String> {
        cookie(headers, LOGIN_COOKIE).map(|value| digest(&value))
    }

    pub fn current_client(&self, ticket: &str) -> Option<Client> {
        self.admission(ticket)?.0.client
    }

    pub fn admits_client(&self, ticket: &str, client: &str) -> bool {
        self.current_client(ticket)
            .is_some_and(|admitted| admitted.id == client)
    }

    pub fn active_clients(&self) -> Vec<Client> {
        let Ok(grants) = self.grants() else {
            return Vec::new();
        };
        let at = now();
        lock(&self.logins)
            .values()
            .filter(|login| {
                login.binding == self.binding && login.expires > at && grants.role(login).is_some()
            })
            .filter_map(|login| login.client.clone())
            .collect()
    }

    pub fn admits_push(&self, client: &str) -> bool {
        if !self.still_linked() {
            return false;
        }
        let at = now();
        let login = lock(&self.logins)
            .values()
            .find(|login| {
                login.binding == self.binding
                    && login.expires > at
                    && login.client.as_ref().is_some_and(|kept| kept.id == client)
            })
            .cloned();
        login.is_some_and(|login| {
            self.grants()
                .is_ok_and(|grants| grants.role(&login).is_some())
        })
    }

    pub fn same_origin(&self, headers: &HeaderMap) -> bool {
        header(headers, "origin").as_deref() == Some(self.origin.as_str())
    }

    pub async fn answer(
        &self,
        method: Method,
        uri: Uri,
        headers: HeaderMap,
        body: bytes::Bytes,
        home: &str,
        runx: Option<&seal::SigningKey>,
    ) -> ResponseResult {
        match (&method, uri.path()) {
            (&Method::GET, LOGIN) => {
                let login = Self::ticket(&headers).and_then(|ticket| self.admission(&ticket));
                let role = login.as_ref().map(|(_, role)| match role {
                    Role::Staff => "staff",
                    Role::Superadmin => "superadmin",
                });
                let client = login
                    .and_then(|(login, _)| login.client)
                    .map(|client| client.id);
                Ok(json_response(
                    StatusCode::OK,
                    &json!({ "label": self.label, "role": role, "client": client, "home": home }),
                ))
            }
            (&Method::GET, "/link/sign-in/start") => {
                let back = query(&uri, "return")
                    .map_or_else(|| "/app/".to_owned(), |hash| destination(&hash));
                self.start(back, None, Self::ticket(&headers)).await
            }
            (&Method::GET, "/link/sign-in/admin/start") => {
                let ticket = Self::ticket(&headers).ok_or_else(required)?;
                let (_, role) = self.admission(&ticket).ok_or_else(required)?;
                if role != Role::Superadmin {
                    return Err(admin_required());
                }
                let wanted = challenge(&uri).ok_or_else(challenge_required)?;
                self.start(
                    format!("{ADMIN}?challenge={wanted}"),
                    Some(ticket.clone()),
                    Some(ticket),
                )
                .await
            }
            (&Method::GET, CALLBACK) => {
                self.callback(
                    query(&uri, "state"),
                    query(&uri, "code"),
                    query(&uri, "iss"),
                    cookie(&headers, PENDING_COOKIE),
                    Self::ticket(&headers),
                )
                .await
            }
            (&Method::POST, "/link/sign-in/client") if self.same_origin(&headers) => {
                self.enroll(&headers, &body, home, runx.map(seal::SigningKey::public))
            }
            (&Method::POST, "/link/sign-in/logout") if self.same_origin(&headers) => {
                self.logout(&headers)
            }
            (&Method::GET, ADMIN) => self.admin(&headers, challenge(&uri), home, runx),
            _ => Err(refused(
                StatusCode::FORBIDDEN,
                "runx refused this sign-in request.",
            )),
        }
    }

    async fn start(
        &self,
        destination: String,
        step_up: Option<String>,
        previous: Option<String>,
    ) -> ResponseResult {
        self.grants().map_err(|_| unavailable())?;
        let _permit = self.starts.try_acquire().map_err(|_| unavailable())?;
        let (url, state, pending) = self
            .provider
            .start(step_up.as_ref().map(|_| FRESH_FOR))
            .await
            .map_err(|_| unavailable())?;
        let browser = mint("oidc").map_err(|_| unavailable())?;
        let mut flows = lock(&self.flows);
        let started = now();
        flows.retain(|_, flow| flow.expires > started);
        if flows.len() >= PENDING_MOST
            && let Some((oldest, _)) = flows.iter().min_by_key(|(_, flow)| flow.expires)
        {
            let expired = oldest.clone();
            flows.remove(&expired);
        }
        flows.insert(
            digest(&browser),
            Flow {
                state: digest(state.secret()),
                expires: started + FLOW_FOR,
                destination,
                pending: Some(pending),
                previous,
                step_up,
            },
        );
        Ok(redirect(url.as_str(), PENDING_COOKIE, &browser, FLOW_FOR))
    }

    async fn callback(
        &self,
        state: Option<String>,
        code: Option<String>,
        issuer: Option<String>,
        browser: Option<String>,
        previous: Option<String>,
    ) -> ResponseResult {
        let failed = || redirect("/app/?signin=failed", PENDING_COOKIE, "", 0);
        let Some(browser) = browser else {
            return Ok(failed());
        };
        let (Some(state), Some(code)) = (state, code) else {
            return Ok(failed());
        };
        if issuer.is_some_and(|issuer| issuer != self.issuer) {
            return Ok(failed());
        }
        let _permit = self.exchanges.try_acquire().map_err(|_| unavailable())?;
        // Claim the exchange once. Keep its browser binding revocable even
        // while the provider is responding, then commit under the same guard
        // as logout. Neither lock is held over a network call.
        let key = digest(&browser);
        let pending = {
            let mut flows = lock(&self.flows);
            flows
                .get_mut(&key)
                .filter(|flow| flow.expires > now() && flow.state == digest(&state))
                .and_then(|flow| flow.pending.take())
        };
        let Some(pending) = pending else {
            return Ok(failed());
        };
        let result = self.provider.finish(pending, code).await;
        let mut flows = lock(&self.flows);
        let at = now();
        let Some(flow) = flows.remove(&key).filter(|flow| flow.expires > at) else {
            return Ok(failed());
        };
        let Ok(identity) = result else {
            return Ok(failed());
        };
        if flow.previous != previous {
            return Ok(failed());
        }
        let step_up = flow.step_up.is_some();
        let client = match flow.step_up {
            Some(ticket) => {
                if previous.as_ref() != Some(&ticket)
                    || identity
                        .authenticated
                        .is_none_or(|time| time < at - FRESH_FOR)
                {
                    return Ok(failed());
                }
                match self.admission(&ticket) {
                    Some((prior, Role::Superadmin)) if prior.subject == identity.subject => {
                        prior.client
                    }
                    _ => return Ok(failed()),
                }
            }
            None => None,
        };
        let staff_claim = self
            .staff_claim
            .as_ref()
            .is_some_and(|claim| claim.matches(&identity));
        let admin_claim = self
            .admin_claim
            .as_ref()
            .is_none_or(|claim| claim.matches(&identity));
        let login = Login {
            binding: self.binding.clone(),
            subject: identity.subject,
            flow: Some(key),
            expires: (at + SESSION_FOR).min(identity.expires),
            authenticated: identity.authenticated,
            staff_claim,
            admin_claim,
            client,
        };
        let grants = self.grants().map_err(|_| unavailable())?;
        let role = grants.role(&login);
        let denied =
            login.expires <= at || role.is_none() || (step_up && role != Some(Role::Superadmin));
        let ticket = mint("browser").map_err(|_| unavailable())?;
        let lifetime = login.expires - at;
        let issued = self.change_logins(|logins| {
            // A verified identity can withdraw a claim on every older login.
            // It must never grant another browser additional authority.
            logins.retain(|_, old| {
                if old.binding != login.binding || old.subject != login.subject {
                    return true;
                }
                old.staff_claim &= login.staff_claim;
                old.admin_claim &= login.admin_claim;
                grants.role(old).is_some()
            });
            if let Some(previous) = previous
                && (!denied || step_up)
            {
                logins.remove(&previous);
            }
            if denied || logins.len() >= LOGIN_MOST {
                return Ok(false);
            }
            logins.insert(digest(&ticket), login);
            Ok(true)
        })?;
        if denied {
            return Ok(redirect("/app/?signin=denied", PENDING_COOKIE, "", 0));
        }
        if !issued {
            return Err(unavailable());
        }
        let mut response = redirect(&flow.destination, LOGIN_COOKIE, &ticket, lifetime);
        response.headers_mut().append(
            http::header::SET_COOKIE,
            cookie_value(PENDING_COOKIE, "", 0),
        );
        Ok(response)
    }

    fn enroll(
        &self,
        headers: &HeaderMap,
        body: &[u8],
        home: &str,
        runx: Option<String>,
    ) -> ResponseResult {
        let ticket = Self::ticket(headers).ok_or_else(required)?;
        let (login, _) = self.admission(&ticket).ok_or_else(required)?;
        let runx = runx.ok_or_else(unavailable)?;
        let enrollment: Enrollment = serde_json::from_slice(body).map_err(|_| invalid_key())?;
        if enrollment.key.len() > 180
            || !seal::decode(&enrollment.key).is_some_and(|bytes| {
                seal::point(&bytes).is_some() && seal::encode(&bytes) == enrollment.key
            })
        {
            return Err(invalid_key());
        }
        let person = self.person(&login.subject)?;
        let identity = runx_contracts::canonical_digest(&[
            self.binding.as_str(),
            person.as_str(),
            enrollment.key.as_str(),
        ])
        .map_err(|_| unavailable())?;
        let id = format!(
            "{BROWSER_CLIENT}_{}",
            identity.strip_prefix("sha256:").ok_or_else(unavailable)?
        );
        let client = self.change_logins(|logins| {
            let login = logins.get(&ticket).ok_or_else(required)?;
            if let Some(client) = &login.client
                && client.key == enrollment.key
            {
                return Ok(client.id.clone());
            }
            if login.client.as_ref().map(|client| &client.id) != enrollment.previous.as_ref() {
                return Err(refused(
                    StatusCode::CONFLICT,
                    "Another tab enrolled this browser. Reload to use its link.",
                ));
            }
            logins.retain(|key, known| {
                key == &ticket || known.client.as_ref().is_none_or(|kept| kept.id != id)
            });
            let login = logins.get_mut(&ticket).ok_or_else(required)?;
            login.client = Some(Client {
                id: id.clone(),
                name: "Signed-in browser".to_owned(),
                key: enrollment.key,
                person,
                linked_at: iso8601_from_unix_millis(wall_millis()),
            });
            Ok(id)
        })?;
        Ok(json_response(
            StatusCode::OK,
            &json!({ "client": client, "home": home, "runx": runx }),
        ))
    }

    fn logout(&self, headers: &HeaderMap) -> ResponseResult {
        let ticket = Self::ticket(headers);
        let pending = cookie(headers, PENDING_COOKIE).map(|value| digest(&value));
        let mut flows = lock(&self.flows);
        flows.retain(|key, flow| {
            Some(key) != pending.as_ref() && (ticket.is_none() || flow.previous != ticket)
        });
        if ticket.is_some() || pending.is_some() {
            self.change_logins(|logins| {
                logins.retain(|key, login| {
                    Some(key) != ticket.as_ref() && (pending.is_none() || login.flow != pending)
                });
                Ok(())
            })?;
        }
        let mut response = empty_response(StatusCode::NO_CONTENT);
        for name in [LOGIN_COOKIE, PENDING_COOKIE] {
            response
                .headers_mut()
                .append(http::header::SET_COOKIE, cookie_value(name, "", 0));
        }
        Ok(response)
    }

    fn person(&self, subject: &str) -> Result<String, Response> {
        runx_contracts::canonical_digest(&[self.issuer.as_str(), subject])
            .map_err(|_| unavailable())
    }

    fn admin(
        &self,
        headers: &HeaderMap,
        challenge: Option<String>,
        home: &str,
        key: Option<&seal::SigningKey>,
    ) -> ResponseResult {
        let ticket = Self::ticket(headers).ok_or_else(required)?;
        let (login, role) = self.admission(&ticket).ok_or_else(required)?;
        if role != Role::Superadmin {
            return Err(admin_required());
        }
        let issued = now();
        let Some(authenticated) = login
            .authenticated
            .filter(|time| *time > issued - FRESH_FOR)
        else {
            return Err(refused(
                StatusCode::FORBIDDEN,
                "Confirm your identity at /link/sign-in/admin/start to prove superadmin access.",
            ));
        };
        let challenge = challenge.ok_or_else(challenge_required)?;
        let key = key.ok_or_else(unavailable)?;
        let proof = json!({
            "scope": ADMIN_SCOPE,
            "home": home,
            "origin": self.origin,
            "person": self.person(&login.subject)?,
            "issuer": self.issuer,
            "challenge": challenge,
            "authenticated_at": authenticated,
            "issued_at": issued,
            "expires_at": (issued + PROOF_FOR).min(authenticated.saturating_add(FRESH_FOR)).min(login.expires),
        });
        let bytes = runx_contracts::to_canonical_bytes(&proof).map_err(|_| unavailable())?;
        let signature = key.sign(&bytes).map_err(|_| unavailable())?;
        Ok(json_response(
            StatusCode::OK,
            &json!({"proof": proof, "signature": seal::encode(&signature)}),
        ))
    }

    fn change_logins<T>(
        &self,
        change: impl FnOnce(&mut BTreeMap<String, Login>) -> Result<T, Response>,
    ) -> Result<T, Response> {
        let mut held = lock(&self.logins);
        let Ok(_lock) = super::lock_link(self.saved.parent().ok_or_else(unavailable)?) else {
            held.clear();
            return Err(unavailable());
        };
        let mut current = held.clone();
        let at = now();
        current.retain(|_, login| login.binding == self.binding && login.expires > at);
        let result = change(&mut current)?;
        if !self.still_linked() {
            return Err(unavailable());
        }
        if write(&self.saved, &current).is_err() {
            // A failed revocation must not leave its predecessor usable.
            // Invalidate all live tickets until a fresh sign-in is persisted.
            held.clear();
            let _ = super::remove(&self.saved);
            return Err(unavailable());
        }
        *held = current;
        Ok(result)
    }
}

type Response = http::Response<Body>;
type ResponseResult = Result<Response, Response>;

pub(super) fn required() -> Response {
    error_response(
        StatusCode::UNAUTHORIZED,
        "link_sign_in_required",
        "Sign in again to open this runx home.",
    )
}

pub(super) fn unavailable() -> Response {
    refused(
        StatusCode::SERVICE_UNAVAILABLE,
        "Sign-in is unavailable for this runx home.",
    )
}

fn admin_required() -> Response {
    refused(StatusCode::FORBIDDEN, "runx superadmin access is required.")
}

fn challenge_required() -> Response {
    refused(
        StatusCode::BAD_REQUEST,
        "A superadmin proof needs a verifier challenge.",
    )
}

fn refused(status: StatusCode, why: &str) -> Response {
    error_response(status, "link_sign_in_refused", why)
}

fn invalid_key() -> Response {
    refused(
        StatusCode::BAD_REQUEST,
        "A browser needs a P-256 public key to open runx.",
    )
}

fn https(url: &Url) -> Result<(), String> {
    if url.scheme() == "https"
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
    {
        return Ok(());
    }
    Err("Sign-in addresses must use HTTPS without credentials or a fragment.".to_owned())
}

fn exact_origin(url: &Url) -> Result<String, String> {
    https(url)?;
    if url.path() != "/" || url.query().is_some() {
        return Err("Sign-in origins must name a host without a path or query.".to_owned());
    }
    Ok(url.origin().ascii_serialization())
}

fn query(uri: &Uri, name: &str) -> Option<String> {
    let mut values =
        url::form_urlencoded::parse(uri.query()?.as_bytes()).filter(|(key, _)| key == name);
    let (_, value) = values.next()?;
    (values.next().is_none() && !value.is_empty()).then(|| value.into_owned())
}

fn challenge(uri: &Uri) -> Option<String> {
    let value = query(uri, "challenge")?;
    (value.len() <= 86
        && seal::decode(&value)
            .is_some_and(|bytes| (16..=64).contains(&bytes.len()) && seal::encode(&bytes) == value))
    .then_some(value)
}

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let mut values = headers
        .get_all(http::header::COOKIE)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .flat_map(|cookie| cookie.split(';'))
        .filter_map(|part| part.trim().split_once('='))
        .filter(|(key, _)| *key == name);
    let (_, value) = values.next()?;
    (values.next().is_none()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
    .then(|| value.to_owned())
}

fn cookie_value(name: &str, value: &str, age: i64) -> http::HeaderValue {
    format!("{name}={value}; Path=/; Max-Age={age}; SameSite=Lax; Secure; HttpOnly")
        .parse()
        .unwrap_or_else(|_| http::HeaderValue::from_static(""))
}

fn redirect(location: &str, name: &str, value: &str, age: i64) -> Response {
    let mut response = empty_response(StatusCode::SEE_OTHER);
    let headers = response.headers_mut();
    headers.insert(
        http::header::LOCATION,
        location
            .parse()
            .unwrap_or_else(|_| http::HeaderValue::from_static("/app/")),
    );
    headers.insert(http::header::SET_COOKIE, cookie_value(name, value, age));
    response
}

fn destination(hash: &str) -> String {
    if hash.starts_with('#')
        && hash.len() <= 2048
        && hash.bytes().all(|byte| byte.is_ascii_graphic())
    {
        format!("/app/{hash}")
    } else {
        "/app/".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sign_in_fixture(dir: &std::path::Path) -> Result<SignIn, String> {
        let issuer = "https://identity.example.test/";
        write(
            &dir.join("link.json"),
            &json!({"home":"test-home","serve":"127.0.0.1:47950"}),
        )?;
        Ok(SignIn {
            bound: read(&dir.join("link.json"))?.ok_or("missing test link")?,
            issuer: issuer.to_owned(),
            origin: "https://runx.example.test".to_owned(),
            label: "Your company".to_owned(),
            binding: "home/issuer/client".to_owned(),
            staff_claim: None,
            admin_claim: None,
            provider: Provider {
                issuer: issuer.to_owned(),
                origins: vec!["https://identity.example.test".to_owned()],
                client_id: "runx".to_owned(),
                client_secret: None,
                additional_scopes: Vec::new(),
                callback: "https://runx.example.test/link/sign-in/callback".to_owned(),
                send: provider::tests::fixture_transport(|_| {
                    Err(std::io::Error::other("Unexpected identity request"))
                }),
            },
            grants: dir.join("browser-access.json"),
            saved: dir.join("browser-sessions.json"),
            flows: Mutex::default(),
            logins: Mutex::default(),
            starts: Semaphore::new(1),
            exchanges: Semaphore::new(1),
        })
    }

    #[test]
    fn live_policy_revokes_the_superadmin_and_browser_with_existing_sessions()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let sign_in = sign_in_fixture(dir.path())?;
        for (subject, claim) in [
            ("staff", true),
            ("admin", true),
            ("local-only", false),
            ("outsider", false),
        ] {
            let id = format!("browser_{subject}");
            lock(&sign_in.logins).insert(
                digest(&id),
                Login {
                    flow: None,
                    binding: sign_in.binding.clone(),
                    subject: subject.to_owned(),
                    expires: now() + 60,
                    authenticated: Some(now()),
                    staff_claim: claim,
                    admin_claim: claim,
                    client: Some(Client {
                        id: subject.to_owned(),
                        name: "Browser".to_owned(),
                        key: "test".to_owned(),
                        person: subject.to_owned(),
                        linked_at: String::new(),
                    }),
                },
            );
        }
        let put_grants = |admins: &[&str], revoked: &[&str]| {
            write(
                &sign_in.grants,
                &json!({"issuer": sign_in.issuer, "superadmins": admins, "revoked": revoked}),
            )
        };
        let key = seal::SigningKey::from_pkcs8(&seal::SigningKey::generate()?)?;
        let admin = |subject: &str| -> Result<StatusCode, Box<dyn std::error::Error>> {
            let mut headers = HeaderMap::new();
            headers.insert(
                http::header::COOKIE,
                format!("{LOGIN_COOKIE}=browser_{subject}").parse()?,
            );
            let response =
                match sign_in.admin(&headers, Some(seal::encode(&[7; 32])), "home", Some(&key)) {
                    Ok(response) | Err(response) => response,
                };
            Ok(response.status())
        };
        put_grants(&["admin", "local-only"], &[])?;
        assert_eq!(admin("staff")?, StatusCode::FORBIDDEN);
        assert_eq!(admin("outsider")?, StatusCode::UNAUTHORIZED);
        assert_eq!(admin("local-only")?, StatusCode::UNAUTHORIZED);
        assert_eq!(admin("admin")?, StatusCode::OK);
        assert!(sign_in.admits_client(&digest("browser_admin"), "admin"));
        assert!(sign_in.admits_push("admin"));

        put_grants(&[], &[])?;
        assert_eq!(admin("admin")?, StatusCode::FORBIDDEN);
        assert!(sign_in.admits_client(&digest("browser_admin"), "admin"));

        put_grants(&[], &["admin"])?;
        assert_eq!(admin("admin")?, StatusCode::UNAUTHORIZED);
        assert!(!sign_in.admits_client(&digest("browser_admin"), "admin"));
        assert!(!sign_in.admits_push("admin"));
        assert!(sign_in.admits_client(&digest("browser_staff"), "staff"));

        put_grants(&["admin"], &[])?;
        assert_eq!(admin("admin")?, StatusCode::OK);
        std::fs::create_dir(&sign_in.saved)?;
        assert!(
            sign_in
                .change_logins(|logins| {
                    logins.remove(&digest("browser_admin"));
                    Ok(())
                })
                .is_err()
        );
        assert_eq!(admin("admin")?, StatusCode::UNAUTHORIZED);
        Ok(())
    }

    #[test]
    fn return_destination_stays_within_the_app() {
        assert_eq!(destination("#talk"), "/app/#talk");
        assert_eq!(destination("#talk\r\n"), "/app/");
        assert_eq!(destination("//elsewhere.example"), "/app/");
    }

    fn response_cookie(response: &Response, name: &str) -> Option<String> {
        response
            .headers()
            .get_all(http::header::SET_COOKIE)
            .iter()
            .find_map(|header| {
                let (key, value) = header.to_str().ok()?.split_once(';')?.0.split_once('=')?;
                (key == name && !value.is_empty()).then(|| value.to_owned())
            })
    }

    #[tokio::test]
    async fn verified_callback_persists_admitted_staff_and_binds_fresh_admin_authentication()
    -> Result<(), Box<dyn std::error::Error>> {
        use provider::tests::{fixture_jwk, fixture_jwt, fixture_key, fixture_transport};
        use std::sync::Arc;

        let issued = now();
        for (case, subject, staff, upgrade, prior_matches, age, expected) in [
            ("staff", "staff", true, false, false, 0, "/app/#talk"),
            (
                "outsider",
                "guest",
                false,
                false,
                false,
                0,
                "/app/?signin=denied",
            ),
            (
                "admin downgrade",
                "admin",
                true,
                true,
                true,
                10,
                "/app/?signin=denied",
            ),
            (
                "ordinary downgrade",
                "admin",
                true,
                false,
                false,
                0,
                "/app/#talk",
            ),
            ("fresh admin", "admin", true, true, true, 10, ADMIN),
            (
                "stale admin",
                "admin",
                true,
                true,
                true,
                FRESH_FOR + 1,
                "/app/?signin=failed",
            ),
            (
                "other account",
                "staff",
                true,
                true,
                true,
                0,
                "/app/?signin=failed",
            ),
            (
                "different browser",
                "admin",
                true,
                true,
                false,
                0,
                "/app/?signin=failed",
            ),
        ] {
            let dir = tempfile::tempdir()?;
            let mut sign_in = sign_in_fixture(dir.path())?;
            if case.ends_with("downgrade") {
                sign_in.admin_claim = Some(Claim {
                    key: "groups".to_owned(),
                    value: "admin".to_owned(),
                });
            }
            sign_in.staff_claim = Some(Claim {
                key: "groups".to_owned(),
                value: "staff".to_owned(),
            });
            write(
                &sign_in.grants,
                &json!({"issuer": sign_in.issuer, "superadmins":["admin"]}),
            )?;
            let prior = digest("prior");
            let existing_client = Client {
                id: "enrolled".to_owned(),
                name: "Browser".to_owned(),
                key: "test-key".to_owned(),
                person: "test-person".to_owned(),
                linked_at: String::new(),
            };
            if upgrade || case == "outsider" || case == "ordinary downgrade" {
                lock(&sign_in.logins).insert(
                    prior.clone(),
                    Login {
                        flow: None,
                        binding: sign_in.binding.clone(),
                        subject: if upgrade { "admin" } else { subject }.to_owned(),
                        expires: issued + 600,
                        authenticated: None,
                        staff_claim: true,
                        admin_claim: true,
                        client: Some(existing_client),
                    },
                );
            }
            let key = fixture_key()?;
            let nonce = Arc::new(Mutex::new(String::new()));
            let observed_nonce = Arc::clone(&nonce);
            let issuer = sign_in.issuer.clone();
            sign_in.provider.send = fixture_transport(move |request| {
                let body = match request.uri().path() {
                    "/.well-known/openid-configuration" => json!({
                        "issuer": issuer,
                        "authorization_endpoint": "https://identity.example.test/authorize",
                        "token_endpoint": "https://identity.example.test/token",
                        "jwks_uri": "https://identity.example.test/keys",
                        "id_token_signing_alg_values_supported": ["EdDSA"],
                    }),
                    "/keys" => json!({"keys":[fixture_jwk(&key)]}),
                    "/token" => {
                        let payload = json!({"iss": issuer, "sub": subject, "aud": "runx",
                            "nonce": *lock(&observed_nonce), "iat": issued, "exp": issued + 2 * SESSION_FOR,
                            "auth_time": issued - age, "groups": if staff { ["staff"] } else { ["other"] }});
                        json!({"access_token":"synthetic", "token_type":"bearer", "id_token":
                            fixture_jwt(&key, &json!({"alg":"EdDSA","kid":"test"}), &payload)})
                    }
                    _ => return Err(std::io::Error::other("Unexpected fixture endpoint")),
                };
                http::Response::builder()
                    .header(http::header::CONTENT_TYPE, "application/json")
                    .body(body.to_string().into_bytes())
                    .map_err(std::io::Error::other)
            });
            let back = if upgrade { ADMIN } else { "/app/#talk" };
            let start = sign_in
                .start(
                    back.to_owned(),
                    upgrade.then(|| prior.clone()),
                    upgrade.then(|| prior.clone()),
                )
                .await
                .map_err(|_| "start refused")?;
            let authorization: Uri = start.headers()[http::header::LOCATION].to_str()?.parse()?;
            *lock(&nonce) = query(&authorization, "nonce").ok_or("missing nonce")?;
            let previous = upgrade.then(|| {
                if prior_matches {
                    prior.clone()
                } else {
                    digest("different-ticket")
                }
            });
            let response = sign_in
                .callback(
                    query(&authorization, "state"),
                    Some("test-code".to_owned()),
                    None,
                    response_cookie(&start, PENDING_COOKIE),
                    previous,
                )
                .await
                .map_err(|_| "callback refused")?;
            assert_eq!(
                response.headers()[http::header::LOCATION],
                expected,
                "{case}"
            );
            let ticket = response_cookie(&response, LOGIN_COOKIE);
            if expected == back {
                let ticket = ticket.ok_or("the callback did not mint a cookie")?;
                let saved: BTreeMap<String, Login> =
                    read(&sign_in.saved)?.ok_or("missing persisted login")?;
                let admitted = &saved[&digest(&ticket)];
                assert_eq!(admitted.subject, subject);
                assert!(
                    admitted.expires >= issued + SESSION_FOR
                        && admitted.expires <= now() + SESSION_FOR
                );
                assert_eq!(
                    admitted.client.as_ref().map(|client| client.id.as_str()),
                    upgrade.then_some("enrolled")
                );
                if case == "ordinary downgrade" {
                    assert!(!saved[&prior].admin_claim);
                    assert!(matches!(sign_in.admission(&prior), Some((_, Role::Staff))));
                } else {
                    assert!(!saved.contains_key(&prior));
                }
            } else {
                assert!(ticket.is_none(), "{case}");
                if case == "outsider" || case == "admin downgrade" {
                    let saved: BTreeMap<String, Login> =
                        read(&sign_in.saved)?.ok_or("missing revocation")?;
                    assert!(!saved.contains_key(&prior));
                    assert!(!lock(&sign_in.logins).contains_key(&prior));
                } else {
                    assert!(!sign_in.saved.exists(), "{case}");
                }
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn the_callback_uses_matching_browser_state_once()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = tempfile::tempdir()?;
        let mut sign_in = sign_in_fixture(dir.path())?;
        write(&sign_in.grants, &json!({"issuer": sign_in.issuer}))?;
        let exchanges = Arc::new(AtomicUsize::new(0));
        let called = Arc::clone(&exchanges);
        sign_in.provider.send = provider::tests::fixture_transport(move |request| {
            if request.uri().path() == "/token" {
                called.fetch_add(1, Ordering::Relaxed);
                return Ok(http::Response::new(
                    br#"{"error":"invalid_grant"}"#.to_vec(),
                ));
            }
            let body = json!({
                "issuer": "https://identity.example.test/",
                "authorization_endpoint": "https://identity.example.test/authorize",
                "token_endpoint": "https://identity.example.test/token",
                "jwks_uri": "https://identity.example.test/keys",
                "id_token_signing_alg_values_supported": ["RS256"],
            });
            Ok(http::Response::new(body.to_string().into_bytes()))
        });
        let Ok(start) = sign_in.start("/app/#talk".to_owned(), None, None).await else {
            return Err("the fixture should start sign-in".into());
        };
        let url = Url::parse(start.headers()[http::header::LOCATION].to_str()?)?;
        let (_, state) = url
            .query_pairs()
            .find(|(key, _)| key == "state")
            .ok_or("missing state")?;
        let browser = start.headers()[http::header::SET_COOKIE]
            .to_str()?
            .strip_prefix(&format!("{PENDING_COOKIE}="))
            .and_then(|value| value.split_once(';'))
            .map(|(ticket, _)| ticket)
            .ok_or("missing browser binding")?;
        let second = sign_in
            .start("/app/".to_owned(), None, None)
            .await
            .map_err(|_| "second start")?;
        let id = response_cookie(&second, PENDING_COOKIE).ok_or("missing cookie")?;
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::COOKIE,
            format!("{PENDING_COOKIE}={id}").parse()?,
        );
        let logout = sign_in.logout(&headers).map_err(|_| "logout")?;
        assert_eq!(
            logout
                .headers()
                .get_all(http::header::SET_COOKIE)
                .iter()
                .count(),
            2
        );
        assert!(!lock(&sign_in.flows).contains_key(&digest(&id)));
        let busy = sign_in.exchanges.try_acquire()?;
        let refused = sign_in
            .callback(
                Some(state.to_string()),
                Some("test-code".to_owned()),
                None,
                Some(browser.to_owned()),
                None,
            )
            .await;
        assert!(refused.is_err_and(|answer| answer.status() == StatusCode::SERVICE_UNAVAILABLE));
        drop(busy);
        for (presented, cookie, expected) in [
            ("unrelated", Some(browser), 0),
            (state.as_ref(), None, 0),
            (state.as_ref(), Some(browser), 1),
            (state.as_ref(), Some(browser), 1),
        ] {
            let response = sign_in
                .callback(
                    Some(presented.to_owned()),
                    Some("test-code".to_owned()),
                    None,
                    cookie.map(str::to_owned),
                    None,
                )
                .await;
            assert!(response.is_ok_and(|answer| answer.status() == StatusCode::SEE_OTHER));
            assert_eq!(exchanges.load(Ordering::Relaxed), expected);
        }
        Ok(())
    }
}
