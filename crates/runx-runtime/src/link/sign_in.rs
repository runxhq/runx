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
pub(super) const SAVED: &str = "browser-sessions.json";
const LOGIN_COOKIE: &str = "__Host-runx_login";
const LOGIN: &str = "/link/sign-in";
const CALLBACK: &str = "/link/sign-in/callback";
const ADMIN: &str = "/link/sign-in/admin";
const ADMIN_SCOPE: &str = "runx.browser.superadmin";
const PROOF_FOR: i64 = 60;
pub(super) const BROWSER_CLIENT: &str = "browser_client";
const EXCHANGES: usize = 4;
const LOGIN_MOST: usize = 256;
const PENDING_MOST: usize = 128;
const FRESH_FOR: i64 = 300;
const FLOW_FOR: i64 = 300;
const SESSION_FOR: i64 = 28_800;
const BROWSER_FOR: i64 = 2 * SESSION_FOR + FLOW_FOR;

fn new_browser() -> Result<String, Response> {
    Ok(format!(
        "{}_{}",
        mint("oidc").map_err(|_| unavailable())?,
        now() + BROWSER_FOR
    ))
}

fn browser_expiry(value: &str) -> Option<i64> {
    value
        .rsplit_once('_')?
        .1
        .parse::<i64>()
        .ok()
        .filter(|until| *until > now())
}

#[derive(Clone, Deserialize, Serialize)]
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

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    key: String,
    value: String,
}

#[derive(Clone)]
pub struct BrowserPolicy(Result<Option<Configured>, String>);

impl BrowserPolicy {
    /// Capture the serving process's policy once, including any refusal.
    #[must_use]
    pub fn load(home: &WorkspaceEnv) -> Self {
        Self(SignIn::load().and_then(|loaded| {
            if let Some(configured) = &loaded {
                SignIn::read_grants(
                    &home.paths().home().join("browser-access.json"),
                    &configured.config.issuer,
                )?;
                let _saved: Option<BTreeMap<String, Login>> = read(&SignIn::saved(home))?;
            }
            Ok(loaded)
        }))
    }

    /// Public configuration only. Secret values never enter the service state.
    ///
    /// # Errors
    /// Returns the configuration fault when this process cannot serve the link.
    pub fn fingerprint(&self) -> Result<String, String> {
        match self.0.as_ref().map_err(Clone::clone)? {
            None => Ok("pairing".to_owned()),
            Some(loaded) => {
                runx_contracts::canonical_digest(&loaded.config).map_err(|e| e.to_string())
            }
        }
    }

    pub(super) fn projection(
        &self,
        home: &WorkspaceEnv,
        link: &super::Link,
    ) -> Result<Option<SignIn>, String> {
        SignIn::from_policy(home, link, self.0.clone()?)
    }

    pub(super) fn serve(
        &self,
        home: &WorkspaceEnv,
        link: &super::Link,
    ) -> Result<Option<SignIn>, String> {
        let result = self.projection(home, link)?;
        if let Some(access) = &result {
            // Outstanding verification at process exit makes the old grants
            // unsuitable for restart. A read-only listing never admits them.
            let mut logins = lock(&access.logins);
            if logins.values().any(|login| login.pending_verification) {
                let _guard = super::lock_link(home.paths().home())?;
                if !access.still_linked_locked()? {
                    return Err("The link changed.".to_owned());
                }
                logins.retain(|_, login| !login.pending_verification);
                write(&access.saved, &*logins)?;
            }
        }
        Ok(result)
    }
}

#[derive(Clone)]
struct Configured {
    config: Config,
    origins: Vec<String>,
    client_secret: Option<ClientSecret>,
    origin: String,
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
    #[serde(default)]
    issued: i64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pending_verification: bool,
    expires: i64,
    authenticated: Option<i64>,
    staff_claim: bool,
    admin_claim: bool,
    client: Option<Client>,
}

impl Login {
    fn current(&self, binding: &str, at: i64) -> bool {
        self.binding == binding && self.expires > at
    }

    fn withdraw(&mut self, issued: i64, staff: bool, admin: bool) {
        if self.issued <= issued {
            self.staff_claim &= staff;
            self.admin_claim &= admin;
        }
    }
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

// Only a pending exchange in this process can race a verified withdrawal.
// Retain the latest evidence for the entire lifetime of such an exchange.
struct Claims {
    issued: i64,
    until: i64,
    staff: bool,
    admin: bool,
}

impl Claims {
    fn observe(&mut self, issued: i64, at: i64, staff: bool, admin: bool) -> bool {
        if issued < self.issued {
            return false;
        }
        if issued == self.issued {
            self.staff &= staff;
            self.admin &= admin;
        } else {
            self.issued = issued;
            self.staff = staff;
            self.admin = admin;
        }
        self.until = at + FLOW_FOR;
        true
    }
}

struct Flow {
    state: String,
    expires: i64,
    destination: String,
    pending: Option<Pending>,
    // The owner in the login map may differ from the presented cookie
    // after a lost callback. Both must stay stable during authorization.
    owner: Option<String>,
    previous: Option<String>,
    step_up: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Logout {
    home: String,
    client: String,
    challenge: String,
    proof: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enrollment {
    key: String,
    proof: String,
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
    claims: Mutex<BTreeMap<String, Claims>>,
    starts: Semaphore,
    exchanges: Semaphore,
}

// A disconnected HTTP request also retires its exchange. Leave restart
// disabled only while another provider result might still revoke a claim.
struct Exchange<'a> {
    access: &'a SignIn,
    permit: Option<tokio::sync::SemaphorePermit<'a>>,
}

impl Drop for Exchange<'_> {
    fn drop(&mut self) {
        if let Some(permit) = self.permit.take() {
            let _ = self.access.change_logins(|_| {
                drop(permit);
                Ok(())
            });
        }
    }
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

    pub(super) fn saved(home: &WorkspaceEnv) -> PathBuf {
        home.paths().home().join(SAVED)
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "The service process owns browser identity and secrets. Workspace dotenv values cannot configure this boundary."
    )]
    fn load() -> Result<Option<Configured>, String> {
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
        Ok(Some(Configured {
            config,
            origins,
            client_secret,
            origin,
        }))
    }

    pub fn open(home: &WorkspaceEnv, link: &super::Link) -> Result<Option<Self>, String> {
        Self::from_policy(home, link, Self::load()?)
    }

    fn from_policy(
        home: &WorkspaceEnv,
        link: &super::Link,
        loaded: Option<Configured>,
    ) -> Result<Option<Self>, String> {
        let Some(Configured {
            config,
            origins,
            client_secret,
            origin,
        }) = loaded
        else {
            return Ok(None);
        };
        let issuer = config.issuer.clone();
        let grants = home.paths().home().join("browser-access.json");
        let saved = Self::saved(home);
        let claim_bytes =
            |claim: Option<&Claim>| claim.map(|claim| [claim.key.clone(), claim.value.clone()]);
        let binding = runx_contracts::canonical_digest(&json!([
            link.home,
            issuer,
            origin,
            config.client_id,
            claim_bytes(config.staff_claim.as_ref()),
            claim_bytes(config.admin_claim.as_ref()),
            config.additional_scopes
        ]))
        .map_err(|error| error.to_string())?;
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
            claims: Mutex::default(),
            starts: Semaphore::new(4),
            exchanges: Semaphore::new(EXCHANGES),
        }))
    }

    pub fn validate_grants(&self) -> Result<(), String> {
        self.grants().map(|_| ())
    }

    fn still_linked(&self) -> Result<bool, String> {
        let _guard = super::lock_link(self.saved.parent().ok_or("missing runx home")?)?;
        self.still_linked_locked()
    }

    fn still_linked_locked(&self) -> Result<bool, String> {
        Ok(
            read::<super::Link>(&self.saved.with_file_name("link.json"))?.is_some_and(|link| {
                link.same(&self.bound) && matches!(link.carried, super::Carried::Served { .. })
            }),
        )
    }

    fn grants(&self) -> Result<Grants, String> {
        Self::read_grants(&self.grants, &self.issuer)
    }

    fn read_grants(path: &std::path::Path, issuer: &str) -> Result<Grants, String> {
        let grants: Grants = read(path)?.ok_or("Browser access has not been configured.")?;
        if grants.issuer != issuer {
            return Err("The browser access policy belongs to a different issuer.".to_owned());
        }
        Ok(grants)
    }

    fn admission(&self, ticket: &str) -> Result<Option<(Login, Role)>, String> {
        let held = lock(&self.logins);
        let Some(login) = held.get(ticket) else {
            return Ok(None);
        };
        if !self.still_linked()? || login.binding != self.binding || login.expires <= now() {
            return Ok(None);
        }
        Ok(self.grants()?.role(login).map(|role| (login.clone(), role)))
    }

    pub fn ticket(&self, headers: &HeaderMap) -> Option<String> {
        // A delayed response can replace the login cookie after logout. It
        // cannot replace the browser generation that logout rotated.
        let ticket = digest(&cookie(headers, LOGIN_COOKIE)?);
        let binding = digest(&cookie(headers, PENDING_COOKIE)?);
        (lock(&self.logins).get(&ticket)?.flow.as_ref() == Some(&binding)).then_some(ticket)
    }

    pub fn current_client(&self, ticket: &str) -> Result<Option<Client>, String> {
        Ok(self.admission(ticket)?.and_then(|(login, _)| login.client))
    }

    pub fn admits_client(&self, ticket: &str, client: &str) -> Result<bool, String> {
        Ok(self
            .current_client(ticket)?
            .is_some_and(|admitted| admitted.id == client))
    }

    pub fn active_clients(&self) -> Vec<Client> {
        let Ok(grants) = self.grants() else {
            return Vec::new();
        };
        let held = lock(&self.logins);
        if !self.still_linked().unwrap_or(false) {
            return Vec::new();
        }
        let at = now();
        held.values()
            .filter(|login| login.current(&self.binding, at) && grants.role(login).is_some())
            .filter_map(|login| login.client.clone())
            .collect()
    }

    pub fn admits_push(&self, client: &str) -> bool {
        let held = lock(&self.logins);
        if !self.still_linked().unwrap_or(false) {
            return false;
        }
        let at = now();
        let login = held
            .values()
            .find(|login| {
                login.current(&self.binding, at)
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
                let ticket = self.ticket(&headers);
                let login = ticket
                    .as_ref()
                    .map(|ticket| self.admission(ticket))
                    .transpose()
                    .map_err(|_| unavailable())?
                    .flatten();
                let role = login.as_ref().map(|(_, role)| match role {
                    Role::Staff => "staff",
                    Role::Superadmin => "superadmin",
                });
                let client = login
                    .and_then(|(login, _)| login.client)
                    .map(|client| client.id);
                let challenge = ticket
                    .filter(|_| role.is_some())
                    .map(|ticket| digest(&ticket));
                let mut response = json_response(
                    StatusCode::OK,
                    &json!({ "label": self.label, "role": role, "client": client, "home": home, "challenge": challenge }),
                );
                if role.is_none()
                    && (cookie(&headers, PENDING_COOKIE)
                        .and_then(|value| browser_expiry(&value))
                        .is_none_or(|expires| expires < now() + SESSION_FOR + FLOW_FOR)
                        || (cookie(&headers, LOGIN_COOKIE).is_some()
                            && self.ticket(&headers).is_none()))
                {
                    // Never leave an enrolled device behind on an older
                    // binding, even when the old grant is temporarily absent.
                    if !self.retire_browser(&headers, None)? {
                        // This probe predates a successful renewal. Its response
                        // must never replace either of the newer cookies.
                        return Ok(response);
                    }
                    let browser = new_browser()?;
                    response.headers_mut().append(
                        http::header::SET_COOKIE,
                        cookie_value(PENDING_COOKIE, &browser, BROWSER_FOR),
                    );
                    if cookie(&headers, LOGIN_COOKIE).is_some() {
                        response
                            .headers_mut()
                            .append(http::header::SET_COOKIE, cookie_value(LOGIN_COOKIE, "", 0));
                    }
                }
                Ok(response)
            }
            (&Method::GET, "/link/sign-in/start") => {
                let back = query(&uri, "return")
                    .map_or_else(|| "/app/".to_owned(), |hash| destination(&hash));
                let Some(browser) =
                    cookie(&headers, PENDING_COOKIE).filter(|v| browser_expiry(v).is_some())
                else {
                    // An old tab can outlive the browser cookie. Return to the
                    // app to establish it before starting authorization.
                    return Ok(redirect(&back));
                };
                // A lost renewal can leave an invalid login cookie beside
                // a live binding. A deliberate sign-in may recover it. The
                // existing owner remains in force until verified completion.
                self.start(back, None, self.ticket(&headers), Some(browser))
                    .await
            }
            (&Method::GET, "/link/sign-in/admin/start") => {
                let ticket = self.ticket(&headers).ok_or_else(required)?;
                let (_, role) = self
                    .admission(&ticket)
                    .map_err(|_| unavailable())?
                    .ok_or_else(required)?;
                if role != Role::Superadmin {
                    return Err(admin_required());
                }
                let wanted = challenge(&uri).ok_or_else(challenge_required)?;
                self.start(
                    format!("{ADMIN}?challenge={wanted}"),
                    Some(ticket.clone()),
                    Some(ticket),
                    cookie(&headers, PENDING_COOKIE),
                )
                .await
            }
            (&Method::GET, CALLBACK) => {
                self.callback(
                    query(&uri, "state"),
                    query(&uri, "code"),
                    query(&uri, "iss"),
                    cookie(&headers, PENDING_COOKIE),
                    self.ticket(&headers),
                )
                .await
            }
            (&Method::POST, "/link/sign-in/client") if self.same_origin(&headers) => {
                self.enroll(&headers, &body, home, runx.map(seal::SigningKey::public))
            }
            (&Method::POST, "/link/sign-in/logout") if self.same_origin(&headers) => {
                let logout: Logout = serde_json::from_slice(&body).map_err(|_| required())?;
                self.logout(&headers, Some(&logout))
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
        pending_cookie: Option<String>,
    ) -> ResponseResult {
        self.grants().map_err(|_| unavailable())?;
        let _permit = self.starts.try_acquire().map_err(|_| unavailable())?;
        let freshness = step_up.as_ref().map(|_| FRESH_FOR);
        // The app bootstraps a shared browser cookie before enabling sign-in.
        // A start never creates or rewrites it, even after delayed discovery.
        let browser = pending_cookie.ok_or_else(required)?;
        let reservation = mint("start").map_err(|_| unavailable())?;
        let key = digest(&browser);
        {
            let mut flows = lock(&self.flows);
            let started = now();
            let owner = lock(&self.logins)
                .iter()
                .find(|(_, login)| {
                    login.flow.as_ref() == Some(&key) && login.current(&self.binding, started)
                })
                .map(|(id, _)| id.clone());
            // Replace pending authority for this browser, including an exchange
            // which already left for the provider and has not returned yet.
            flows.retain(|other, flow| {
                flow.expires > started
                    && other != &key
                    && (previous.is_none() || flow.previous != previous)
            });
            if flows.len() >= PENDING_MOST
                && let Some((oldest, _)) = flows.iter().min_by_key(|(_, flow)| flow.expires)
            {
                let expired = oldest.clone();
                flows.remove(&expired);
            }
            flows.insert(
                key.clone(),
                Flow {
                    state: reservation.clone(),
                    expires: started + FLOW_FOR,
                    destination,
                    pending: None,
                    owner,
                    previous,
                    step_up,
                },
            );
        }
        let result = self.provider.start(freshness).await;
        let mut flows = lock(&self.flows);
        if !flows
            .get(&key)
            .is_some_and(|flow| flow.state == reservation)
        {
            return Err(required());
        }
        let Ok((url, state, pending)) = result else {
            flows.remove(&key);
            return Err(unavailable());
        };
        let flow = flows
            .get_mut(&key)
            .filter(|flow| flow.expires > now())
            .ok_or_else(required)?;
        flow.pending = Some(pending);
        flow.state = digest(state.secret());
        Ok(redirect(url.as_str()))
    }

    async fn callback(
        &self,
        state: Option<String>,
        code: Option<String>,
        issuer: Option<String>,
        browser: Option<String>,
        previous: Option<String>,
    ) -> ResponseResult {
        let failed = || redirect("/app/?signin=failed");
        let Some(browser) = browser else {
            return Ok(failed());
        };
        let (Some(state), Some(code)) = (state, code) else {
            return Ok(failed());
        };
        if issuer.is_some_and(|issuer| issuer != self.issuer) {
            return Ok(failed());
        }

        // Claim the exchange once. Keep its browser binding revocable even
        // while the provider is responding, then commit under the same guard
        // as logout. Neither lock is held over a network call.
        let key = digest(&browser);
        let (pending, permit) = {
            let mut flows = lock(&self.flows);
            let held = lock(&self.logins);
            let Some(flow) = flows
                .get_mut(&key)
                .filter(|flow| flow.expires > now() && flow.state == digest(&state))
                .filter(|flow| flow.pending.is_some())
            else {
                return Ok(failed());
            };
            let permit = self.exchanges.try_acquire().map_err(|_| unavailable())?;
            let pending = flow.pending.take().ok_or_else(unavailable)?;
            {
                // Keep enrolled clients visible to read-only listings but
                // make the snapshot ineligible for restart before the await.
                let _lock = super::lock_link(self.saved.parent().ok_or_else(unavailable)?)
                    .map_err(|_| unavailable())?;
                if !self.still_linked_locked().unwrap_or(false) {
                    return Err(unavailable());
                }
                self.persist(&held).map_err(|_| unavailable())?;
            }
            (pending, permit)
        };
        let mut exchange = Exchange {
            access: self,
            permit: Some(permit),
        };
        let result = self.provider.finish(pending, code).await;
        let permit = exchange.permit.take();
        let mut flows = lock(&self.flows);
        let at = now();
        let flow = flows
            .get(&key)
            .is_some_and(|flow| flow.state == digest(&state))
            .then(|| flows.remove(&key))
            .flatten()
            .filter(|flow| flow.expires > at && flow.previous == previous);
        let Ok(identity) = result else {
            self.change_logins(|_| {
                drop(permit);
                Ok(())
            })?;
            return Ok(failed());
        };
        let step_up = flow.as_ref().and_then(|flow| flow.step_up.as_ref());
        let mut valid = flow.is_some();
        let client = step_up.and_then(|ticket| {
            let prior = self
                .admission(ticket)
                .ok()
                .flatten()
                .filter(|(prior, role)| {
                    previous.as_ref() == Some(ticket)
                        && prior.subject == identity.subject
                        && *role == Role::Superadmin
                        && identity
                            .authenticated
                            .is_some_and(|time| time >= at - FRESH_FOR)
                });
            valid &= prior.is_some();
            prior.and_then(|(login, _)| login.client)
        });
        let staff = self
            .staff_claim
            .as_ref()
            .is_some_and(|claim| claim.matches(&identity));
        let admin = self
            .admin_claim
            .as_ref()
            .is_none_or(|claim| claim.matches(&identity));
        let mut claims = lock(&self.claims);
        claims.retain(|_, known| known.until >= at);
        let latest = claims.entry(identity.subject.clone()).or_insert(Claims {
            issued: identity.issued,
            until: at + FLOW_FOR,
            staff,
            admin,
        });
        valid &= latest.observe(identity.issued, at, staff, admin);
        let login = Login {
            binding: self.binding.clone(),
            subject: identity.subject,
            flow: Some(key),
            issued: identity.issued,
            pending_verification: false,
            expires: (at + SESSION_FOR)
                .min(identity.expires)
                .min(browser_expiry(&browser).unwrap_or(at)),
            authenticated: identity.authenticated,
            staff_claim: latest.staff,
            admin_claim: latest.admin,
            client,
        };
        let grants = self.grants().ok();
        let role = grants.as_ref().and_then(|policy| policy.role(&login));
        let denied = login.expires <= at
            || role.is_none()
            || (step_up.is_some() && role != Some(Role::Superadmin));
        let ticket = mint("browser").ok();
        let lifetime = login.expires - at;
        let issued = self.change_logins(|logins| {
            drop(permit);
            let owner = logins
                .iter()
                .find(|(_, old)| old.flow == login.flow)
                .map(|(id, _)| id);
            valid &= flow
                .as_ref()
                .is_some_and(|flow| flow.owner.as_ref() == owner);
            // A withdrawal is authoritative even if local policy is unreadable,
            // the browser signed out or the requested step-up cannot complete.
            logins.retain(|_, old| {
                if old.binding != login.binding || old.subject != login.subject {
                    return true;
                }
                // Apply each withdrawal at its own evidence time even if a
                // later regrant has already completed on a different browser.
                old.withdraw(identity.issued, staff, admin);
                grants
                    .as_ref()
                    .is_some_and(|policy| policy.role(old).is_some())
            });
            // The enrollment may have moved between checking the provider
            // proof and acquiring the login writer. Never recreate a displaced
            // client from the step-up snapshot.
            if let Some(prior) = step_up {
                valid &= logins.get(prior).is_some_and(|current| {
                    current.subject == login.subject && current.client == login.client
                });
            }
            if !valid {
                return Ok(false);
            }
            if let Some(old) = previous.as_ref()
                && (!denied || step_up.is_some())
            {
                logins.remove(old);
                flows.retain(|_, pending| pending.previous != previous);
            }
            let Some(ticket) = &ticket else {
                return Ok(false);
            };
            if denied {
                return Ok(false);
            }
            // The browser binding can outlive its ticket cookie. One browser
            // has only one current account, including for push enrollment.
            logins.retain(|_, old| old.flow != login.flow);
            if logins.len() >= LOGIN_MOST {
                return Ok(false);
            }
            logins.insert(digest(ticket), login);
            Ok(true)
        })?;
        if grants.is_none() {
            return Err(unavailable());
        }
        let Some(flow) = flow.filter(|_| valid) else {
            return Ok(failed());
        };
        if denied {
            return Ok(redirect("/app/?signin=denied"));
        }
        let ticket = ticket.filter(|_| issued).ok_or_else(unavailable)?;
        let mut response = redirect(&flow.destination);
        response.headers_mut().append(
            http::header::SET_COOKIE,
            cookie_value(LOGIN_COOKIE, &ticket, lifetime),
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
        let ticket = self.ticket(headers).ok_or_else(required)?;
        let (login, _) = self
            .admission(&ticket)
            .map_err(|_| unavailable())?
            .ok_or_else(required)?;
        let runx = runx.ok_or_else(unavailable)?;
        let enrollment: Enrollment = serde_json::from_slice(body).map_err(|_| invalid_key())?;
        // The public key is visible to other devices. Only a signature
        // bound to this login can transfer its push enrollment.
        let words = format!("runx.browser.enroll\n{}", digest(&ticket));
        if enrollment.key.len() > 180
            || enrollment.proof.len() > 100
            || !seal::signed_by(&enrollment.key, words.as_bytes(), &enrollment.proof)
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
            let same = login
                .client
                .as_ref()
                .is_some_and(|client| client.key == enrollment.key);
            if !same
                && login.client.as_ref().map(|client| &client.id) != enrollment.previous.as_ref()
            {
                return Err(refused(
                    StatusCode::CONFLICT,
                    "Another tab enrolled this browser. Reload to use its link.",
                ));
            }
            logins.retain(|key, known| {
                key == &ticket
                    || known
                        .client
                        .as_ref()
                        .is_none_or(|kept| kept.key != enrollment.key && kept.id != id)
            });
            if same {
                return Ok(id);
            }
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

    fn retire_browser(
        &self,
        headers: &HeaderMap,
        logout: Option<&Logout>,
    ) -> Result<bool, Response> {
        // Revocation identifies the presented record even when the old
        // browser binding is no longer usable for admission.
        let ticket = cookie(headers, LOGIN_COOKIE).map(|value| digest(&value));
        let pending = cookie(headers, PENDING_COOKIE).map(|value| digest(&value));
        let mut flows = lock(&self.flows);
        if logout.is_some() || ticket.is_some() || pending.is_some() {
            return self.change_logins(|logins| {
                // A request may be older than the current owner of this
                // browser. Reconcile only its own ticket under the writer.
                if logout.is_none()
                    && pending.is_some()
                    && logins
                        .iter()
                        .any(|(id, login)| login.flow == pending && Some(id) != ticket.as_ref())
                {
                    return Ok(false);
                }
                // A retained browser key can retire its own enrollment after
                // cookie loss. A proof from an older login cannot revoke a new one.
                let mut ticket = ticket;
                if let Some(logout) = logout {
                    let owner = logins.iter().find_map(|(id, login)| {
                        login
                            .client
                            .as_ref()
                            .filter(|client| client.id == logout.client)
                            .map(|client| (id, client))
                    });
                    if let Some((id, client)) = owner {
                        let words = format!(
                            "runx.browser.logout\n{}\n{}\n{}",
                            logout.home, logout.client, logout.challenge
                        );
                        if logout.challenge.len() > 100
                            || !seal::signed_by(&client.key, words.as_bytes(), &logout.proof)
                            || ticket.as_ref().is_some_and(|current| {
                                current != id && logins.contains_key(current)
                            })
                            || logins.iter().any(|(other, held)| {
                                other != id && pending.is_some() && held.flow == pending
                            })
                        {
                            return Err(required());
                        }
                        let current = digest(id);
                        if logout.challenge != current {
                            // The key owner proved possession with an older
                            // challenge. Reveal only what it must sign now,
                            // without granting a session or consuming a login.
                            return Err(json_response(
                                StatusCode::CONFLICT,
                                &json!({
                                    "code":"link_logout_renewed","challenge":current
                                }),
                            ));
                        }
                        ticket = Some(id.clone());
                    } else if ticket.as_ref().is_some_and(|id| logins.contains_key(id))
                        || logins
                            .values()
                            .any(|login| pending.is_some() && login.flow == pending)
                    {
                        return Err(required());
                    }
                }
                if pending.is_some()
                    && logins
                        .iter()
                        .any(|(id, login)| login.flow == pending && Some(id) != ticket.as_ref())
                {
                    return Err(required());
                }
                let prior = ticket
                    .as_ref()
                    .and_then(|key| logins.get(key))
                    .and_then(|login| login.flow.clone());
                let retiring = |browser: &String| {
                    Some(browser) == pending.as_ref() || Some(browser) == prior.as_ref()
                };
                flows.retain(|key, flow| {
                    !retiring(key) && (ticket.is_none() || flow.previous != ticket)
                });
                logins.retain(|key, login| {
                    Some(key) != ticket.as_ref() && !login.flow.as_ref().is_some_and(retiring)
                });
                Ok(true)
            });
        }
        Ok(true)
    }

    fn logout(&self, headers: &HeaderMap, logout: Option<&Logout>) -> ResponseResult {
        // Only the home that issued the enrollment can confirm retirement,
        // even on an idempotent retry after the login is already gone.
        if logout.is_some_and(|request| request.home != self.bound.home) {
            return Err(required());
        }
        if !self.retire_browser(headers, logout)? {
            return Err(required());
        }
        let mut response = empty_response(StatusCode::NO_CONTENT);
        response
            .headers_mut()
            .append(http::header::SET_COOKIE, cookie_value(LOGIN_COOKIE, "", 0));
        // The app offers the next sign-in without a page reload. Rotate the
        // browser generation now, after all its previous authority is gone.
        let next = new_browser()?;
        response.headers_mut().append(
            http::header::SET_COOKIE,
            cookie_value(PENDING_COOKIE, &next, BROWSER_FOR),
        );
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
        let ticket = self.ticket(headers).ok_or_else(required)?;
        let (login, role) = self
            .admission(&ticket)
            .map_err(|_| unavailable())?
            .ok_or_else(required)?;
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

    fn persist(&self, logins: &BTreeMap<String, Login>) -> Result<(), String> {
        if self.exchanges.available_permits() == EXCHANGES {
            return write(&self.saved, logins);
        }
        let mut projection = logins.clone();
        for login in projection.values_mut() {
            login.pending_verification = true;
        }
        write(&self.saved, &projection)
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
        current.retain(|_, login| login.current(&self.binding, at));
        let result = change(&mut current)?;
        if !self.still_linked_locked().unwrap_or(false) {
            held.clear();
            return Err(unavailable());
        }
        if self.persist(&current).is_err() {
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
    error_response(
        StatusCode::SERVICE_UNAVAILABLE,
        "link_sign_in_unavailable",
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
        && !value.is_empty()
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

fn redirect(location: &str) -> Response {
    let mut response = empty_response(StatusCode::SEE_OTHER);
    let headers = response.headers_mut();
    headers.insert(
        http::header::LOCATION,
        location
            .parse()
            .unwrap_or_else(|_| http::HeaderValue::from_static("/app/")),
    );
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
            claims: Mutex::default(),
            starts: Semaphore::new(1),
            exchanges: Semaphore::new(EXCHANGES),
        })
    }

    #[test]
    fn only_the_key_holder_can_displace_another_accounts_enrollment()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let access = sign_in_fixture(dir.path())?;
        write(&access.grants, &json!({"issuer":access.issuer}))?;
        let key = seal::SigningKey::from_pkcs8(&seal::SigningKey::generate()?)?;
        for subject in ["one", "two"] {
            let cookie = format!("browser_{subject}");
            let binding = format!("binding_{subject}");
            let ticket = digest(&cookie);
            lock(&access.logins).insert(
                ticket.clone(),
                Login {
                    flow: Some(digest(&binding)),
                    issued: now(),
                    pending_verification: false,
                    binding: access.binding.clone(),
                    subject: subject.into(),
                    expires: now() + 600,
                    authenticated: None,
                    staff_claim: true,
                    admin_claim: false,
                    client: None,
                },
            );
            let mut headers = HeaderMap::new();
            headers.insert(
                http::header::COOKIE,
                format!("{LOGIN_COOKIE}={cookie}; {PENDING_COOKIE}={binding}").parse()?,
            );
            let enroll = |challenge: &str| -> Result<bool, String> {
                let words = format!("runx.browser.enroll\n{challenge}");
                let proof = seal::encode(&key.sign(words.as_bytes())?);
                let body = json!({"key":key.public(),"proof":proof});
                Ok(access
                    .enroll(
                        &headers,
                        body.to_string().as_bytes(),
                        "test-home",
                        Some(key.public()),
                    )
                    .is_ok())
            };
            if subject == "two" {
                let first = access
                    .current_client(&digest("browser_one"))?
                    .ok_or("first")?;
                assert!(!enroll(&digest(&digest("browser_one")))?);
                assert!(access.admits_push(&first.id));
                assert!(enroll(&digest(&ticket))?);
                assert!(!access.admits_push(&first.id));
            } else {
                assert!(enroll(&digest(&ticket))?);
            }
        }
        let saved: BTreeMap<String, Login> = read(&access.saved)?.ok_or("saved")?;
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[&digest("browser_two")].subject, "two");
        let ticket = digest("browser_two");
        let client = access.current_client(&ticket)?.ok_or("client")?.id;
        let mut logout = Logout {
            home: access.bound.home.clone(),
            client,
            challenge: digest("before-renewal"),
            proof: "invalid".to_owned(),
        };
        assert!(access.logout(&HeaderMap::new(), Some(&logout)).is_err());
        assert!(access.admits_push(&logout.client));
        std::fs::remove_file(&access.grants)?;
        logout.proof = seal::encode(
            &key.sign(
                format!(
                    "runx.browser.logout\n{}\n{}\n{}",
                    logout.home, logout.client, logout.challenge
                )
                .as_bytes(),
            )?,
        );
        let renewed = access
            .logout(&HeaderMap::new(), Some(&logout))
            .err()
            .ok_or("stale logout")?;
        assert_eq!(renewed.status(), StatusCode::CONFLICT);
        assert!(lock(&access.logins).contains_key(&ticket));
        logout.challenge = digest(&ticket);
        logout.proof = seal::encode(
            &key.sign(
                format!(
                    "runx.browser.logout\n{}\n{}\n{}",
                    logout.home, logout.client, logout.challenge
                )
                .as_bytes(),
            )?,
        );
        assert!(access.logout(&HeaderMap::new(), Some(&logout)).is_ok());
        assert!(!access.admits_push(&logout.client));
        assert!(access.logout(&HeaderMap::new(), Some(&logout)).is_ok());
        logout.home = "another-home".into();
        assert_eq!(
            access
                .logout(&HeaderMap::new(), Some(&logout))
                .err()
                .ok_or("wrong home")?
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert!(
            read::<BTreeMap<String, Login>>(&access.saved)?.is_some_and(|saved| saved.is_empty())
        );
        Ok(())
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
                    flow: Some(digest("test_binding")),
                    issued: 0,
                    pending_verification: false,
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
                format!("{LOGIN_COOKIE}=browser_{subject}; {PENDING_COOKIE}=test_binding")
                    .parse()?,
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
        assert!(sign_in.admits_client(&digest("browser_admin"), "admin")?);
        assert!(sign_in.admits_push("admin"));

        put_grants(&[], &[])?;
        assert_eq!(admin("admin")?, StatusCode::FORBIDDEN);
        assert!(sign_in.admits_client(&digest("browser_admin"), "admin")?);

        put_grants(&[], &["admin"])?;
        assert_eq!(admin("admin")?, StatusCode::UNAUTHORIZED);
        assert!(!sign_in.admits_client(&digest("browser_admin"), "admin")?);
        assert!(!sign_in.admits_push("admin"));
        assert!(sign_in.admits_client(&digest("browser_staff"), "staff")?);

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

    #[tokio::test]
    async fn rotating_an_expired_binding_retires_its_enrollment()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let mut access = sign_in_fixture(root.path())?;
        access.provider.send = provider::tests::fixture_transport(|_| {
            let body = json!({
                "issuer": "https://identity.example.test/",
                "authorization_endpoint": "https://identity.example.test/authorize",
                "token_endpoint": "https://identity.example.test/token",
                "jwks_uri": "https://identity.example.test/keys",
                "id_token_signing_alg_values_supported": ["RS256"],
            });
            Ok(http::Response::new(body.to_string().into_bytes()))
        });
        let browser = format!("oidc_first_{}", now() + 60);
        let ticket = digest("old");
        let login = Login {
            flow: Some(digest(&browser)),
            subject: "first".into(),
            binding: access.binding.clone(),
            issued: now(),
            pending_verification: false,
            expires: now() + 60,
            authenticated: None,
            staff_claim: true,
            admin_claim: false,
            client: Some(Client {
                id: "old-client".into(),
                name: "dev".into(),
                person: "first".into(),
                key: String::new(),
                linked_at: String::new(),
            }),
        };
        access
            .change_logins(|logins| {
                logins.insert(ticket.clone(), login);
                Ok(())
            })
            .map_err(|_| "seed")?;
        write(
            &access.grants,
            &json!({"issuer":access.issuer,"revoked":["first"]}),
        )?;
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::COOKIE,
            format!("{LOGIN_COOKIE}=superseded; {PENDING_COOKIE}={browser}").parse()?,
        );
        for path in [LOGIN, "/link/sign-in/start"] {
            let stale = access
                .answer(
                    Method::GET,
                    path.parse()?,
                    headers.clone(),
                    bytes::Bytes::new(),
                    "home",
                    None,
                )
                .await
                .map_err(|_| "stale probe")?;
            assert!(stale.headers().get(http::header::SET_COOKIE).is_none());
            if path != LOGIN {
                assert!(
                    stale.headers()[http::header::LOCATION]
                        .to_str()?
                        .starts_with("https://identity.example.test/authorize?")
                );
                assert_eq!(
                    lock(&access.flows)[&digest(&browser)].owner.as_ref(),
                    Some(&ticket)
                );
            }
            assert!(lock(&access.logins).contains_key(&ticket));
            assert!(
                read::<BTreeMap<String, Login>>(&access.saved)?
                    .ok_or("saved")?
                    .contains_key(&ticket)
            );
        }
        let original = access.binding.clone();
        access.binding = "reconfigured".to_owned();
        access
            .start("/app/".to_owned(), None, None, Some(browser.clone()))
            .await
            .map_err(|_| "start after policy change")?;
        assert_eq!(lock(&access.flows)[&digest(&browser)].owner, None);
        access.binding = original;
        headers.insert(
            http::header::COOKIE,
            format!("{LOGIN_COOKIE}=old; {PENDING_COOKIE}={browser}").parse()?,
        );
        let mode = access
            .answer(
                Method::GET,
                LOGIN.parse()?,
                headers,
                bytes::Bytes::new(),
                "home",
                None,
            )
            .await
            .map_err(|_| "mode")?;
        let next = response_cookie(&mode, PENDING_COOKIE).ok_or("rotate")?;
        assert_ne!(browser, next);
        write(&access.grants, &json!({"issuer":access.issuer}))?;
        assert!(!access.admits_push("old-client"));
        assert!(access.current_client(&ticket)?.is_none());
        assert!(
            read::<BTreeMap<String, Login>>(&access.saved)?
                .ok_or("saved")?
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn older_or_conflicting_evidence_cannot_restore_a_claim() {
        let mut claims = Claims {
            issued: 11,
            until: 50,
            staff: true,
            admin: false,
        };
        assert!(!claims.observe(10, 12, true, true));
        assert!(claims.observe(11, 12, true, true));
        assert!(!claims.admin);
        assert!(claims.observe(12, 12, true, true));
        assert!(claims.admin);
    }

    #[test]
    fn delayed_withdrawal_retires_only_preexisting_evidence() {
        let mut old = Login {
            binding: String::new(),
            subject: "staff".into(),
            flow: None,
            issued: 10,
            expires: 100,
            authenticated: None,
            staff_claim: true,
            admin_claim: true,
            client: None,
            pending_verification: false,
        };
        let mut new = Login {
            issued: 30,
            ..old.clone()
        };
        for login in [&mut old, &mut new] {
            login.withdraw(20, false, false);
            login.withdraw(30, true, true);
        }
        assert!(!old.admin_claim && !old.staff_claim);
        assert!(new.admin_claim && new.staff_claim);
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
                        issued: 0,
                        pending_verification: false,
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
            if case == "ordinary downgrade" {
                // Hold an actual verified exchange at the provider boundary.
                // Dropping it must restore restart eligibility. Signing out
                // during the next exchange must prevent late admission.
                let original = Arc::clone(&sign_in.provider.send);
                let resume = Arc::new(tokio::sync::Notify::new());
                let gate = Arc::clone(&resume);
                let inner = Arc::clone(&original);
                sign_in.provider.send = Arc::new(move |request| {
                    let wait = Arc::clone(&gate);
                    let token = request.uri().path() == "/token";
                    let send = Arc::clone(&inner);
                    Box::pin(async move {
                        if token {
                            wait.notified().await;
                        }
                        send(request).await
                    })
                });
                for attempt in ["positive", "cancel", "logout"] {
                    let browser = new_browser().map_err(|_| "binding")?;
                    let start = sign_in
                        .start("/app/".into(), None, None, Some(browser.clone()))
                        .await
                        .map_err(|_| "start")?;
                    let url: Uri = start.headers()[http::header::LOCATION].to_str()?.parse()?;
                    *lock(&nonce) = query(&url, "nonce").ok_or("nonce")?;
                    let mut response = Box::pin(sign_in.callback(
                        query(&url, "state"),
                        Some("held-code".into()),
                        None,
                        Some(browser.clone()),
                        None,
                    ));
                    assert!(
                        response
                            .as_mut()
                            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                            .is_pending()
                    );
                    let snapshot = || {
                        read::<BTreeMap<String, Login>>(&sign_in.saved)
                            .ok()
                            .flatten()
                            .and_then(|mut saved| saved.remove(&prior))
                            .ok_or("prior disappeared")
                    };
                    assert!(snapshot()?.pending_verification);
                    assert!(snapshot()?.client.is_some());
                    assert_eq!(sign_in.active_clients().len(), 1);
                    if attempt == "positive" {
                        resume.notify_one();
                        let ok = response.await.map_err(|_| "positive callback")?;
                        let raw = response_cookie(&ok, LOGIN_COOKIE)
                            .ok_or("valid held exchange was rejected")?;
                        let mut headers = HeaderMap::new();
                        let other = new_browser().map_err(|_| "changed binding")?;
                        headers.insert(
                            http::header::COOKIE,
                            format!("{LOGIN_COOKIE}={raw}; {PENDING_COOKIE}={other}").parse()?,
                        );
                        assert!(sign_in.ticket(&headers).is_none());
                        sign_in
                            .logout(&headers, None)
                            .map_err(|_| "logout after rotation")?;
                        assert!(!lock(&sign_in.logins).contains_key(&digest(&raw)));
                    } else if attempt == "cancel" {
                        drop(response);
                    } else {
                        let latest = sign_in
                            .start("/app/".into(), None, None, Some(browser.clone()))
                            .await
                            .map_err(|_| "replace")?;
                        let url: Uri =
                            latest.headers()[http::header::LOCATION].to_str()?.parse()?;
                        let mut headers = HeaderMap::new();
                        headers.insert(
                            http::header::COOKIE,
                            format!("{PENDING_COOKIE}={browser}").parse()?,
                        );
                        sign_in.logout(&headers, None).map_err(|_| "logout")?;
                        resume.notify_one();
                        let late = response.await.map_err(|_| "late callback")?;
                        assert!(response_cookie(&late, LOGIN_COOKIE).is_none());
                        let other = sign_in
                            .callback(
                                query(&url, "state"),
                                Some("stale".into()),
                                None,
                                Some(browser),
                                None,
                            )
                            .await
                            .map_err(|_| "second callback")?;
                        assert!(response_cookie(&other, LOGIN_COOKIE).is_none());
                        assert_eq!(lock(&sign_in.logins).len(), 1);
                    }
                    assert!(!snapshot()?.pending_verification);
                }
                sign_in.provider.send = original;
            }
            let browser = new_browser().map_err(|_| "browser")?;
            if case == "staff" {
                lock(&sign_in.logins).insert(
                    prior.clone(),
                    Login {
                        binding: sign_in.binding.clone(),
                        flow: Some(digest(&browser)),
                        issued,
                        pending_verification: false,
                        subject: "another-person".into(),
                        expires: issued + 600,
                        authenticated: None,
                        staff_claim: true,
                        admin_claim: false,
                        client: Some(Client {
                            id: "left-behind".into(),
                            name: "Browser".into(),
                            key: "test-key".into(),
                            person: "previous".into(),
                            linked_at: String::new(),
                        }),
                    },
                );
                assert!(sign_in.admits_push("left-behind"));
            }
            let back = if upgrade { ADMIN } else { "/app/#talk" };
            let start = sign_in
                .start(
                    back.to_owned(),
                    upgrade.then(|| prior.clone()),
                    upgrade.then(|| prior.clone()),
                    Some(browser.clone()),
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
                    Some(browser.clone()),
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
                assert!(!sign_in.admits_push("left-behind"));
                let mut headers = HeaderMap::new();
                headers.insert(
                    http::header::COOKIE,
                    format!("{LOGIN_COOKIE}={ticket}; {PENDING_COOKIE}={browser}").parse()?,
                );
                assert!(sign_in.ticket(&headers).is_some());
                // A competing initial probe set a different binding. Even a
                // valid late callback cookie must be useless after rotation.
                let other = new_browser().map_err(|_| "other")?;
                headers.insert(
                    http::header::COOKIE,
                    format!("{LOGIN_COOKIE}={ticket}; {PENDING_COOKIE}={other}").parse()?,
                );
                assert!(sign_in.ticket(&headers).is_none());
                assert!(admitted.expires <= browser_expiry(&browser).ok_or("expiry")?);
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
                    assert!(matches!(sign_in.admission(&prior)?, Some((_, Role::Staff))));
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
                    let saved: BTreeMap<String, Login> =
                        read(&sign_in.saved)?.ok_or("missing reconciled state")?;
                    assert_eq!(saved.len(), 1, "{case}");
                    assert!(saved.contains_key(&prior), "{case}");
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
        assert!(
            sign_in
                .start("/app/".to_owned(), None, None, None)
                .await
                .is_err()
        );
        let mode = sign_in
            .answer(
                Method::GET,
                LOGIN.parse()?,
                HeaderMap::new(),
                bytes::Bytes::new(),
                "test-home",
                None,
            )
            .await
            .map_err(|_| "mode")?;
        let binding = response_cookie(&mode, PENDING_COOKIE).ok_or("missing browser cookie")?;
        let browser = binding.as_str();
        let Ok(start) = sign_in
            .start("/app/#talk".to_owned(), None, None, Some(binding.clone()))
            .await
        else {
            return Err("the fixture should start sign-in".into());
        };
        let url = Url::parse(start.headers()[http::header::LOCATION].to_str()?)?;
        let (_, state) = url
            .query_pairs()
            .find(|(key, _)| key == "state")
            .ok_or("missing state")?;
        assert!(!start.headers().contains_key(http::header::SET_COOKIE));
        let id = "second".to_owned();
        let second = sign_in
            .start("/app/".to_owned(), None, None, Some(id.clone()))
            .await
            .map_err(|_| "second start")?;
        let prior: Uri = second.headers()[http::header::LOCATION].to_str()?.parse()?;
        sign_in
            .start("/app/".to_owned(), None, None, Some(id.clone()))
            .await
            .map_err(|_| "replacing pending exchange")?;
        let current = lock(&sign_in.flows)[&digest(&id)].state.clone();
        sign_in
            .callback(
                query(&prior, "state"),
                Some("old".to_owned()),
                None,
                Some(id.clone()),
                None,
            )
            .await
            .map_err(|_| "stale callback")?;
        assert_eq!(lock(&sign_in.flows)[&digest(&id)].state, current);
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::COOKIE,
            format!("{PENDING_COOKIE}={id}").parse()?,
        );
        let logout = sign_in.logout(&headers, None).map_err(|_| "logout")?;
        assert_eq!(
            logout
                .headers()
                .get_all(http::header::SET_COOKIE)
                .iter()
                .count(),
            2
        );
        let next = response_cookie(&logout, PENDING_COOKIE).ok_or("missing new browser binding")?;
        assert_ne!(next, id);
        assert!(!lock(&sign_in.flows).contains_key(&digest(&id)));
        let busy = sign_in
            .exchanges
            .try_acquire_many(u32::try_from(EXCHANGES)?)?;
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
