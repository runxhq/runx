//! The link (`docs/link.md`): runx and a client, such as the app, reaching
//! runx at the address runx serves, or through a relay runx dials, which
//! carries each request down one connection as a frame. A code `issue_code`
//! makes is entered in the client, which proves its key with it, and runx
//! answers with its own link key and a proof keyed by the code. Each session
//! is sealed between the client and runx, so a relay can drop a message but
//! never read, forge or replay one. The always-on runx holds the link while
//! it's on (`hold`), and serves each client's session its control server, as
//! the client's person.

mod handler;
mod notify;
mod push;
pub mod seal;
mod sign_in;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use ring::rand::{SecureRandom as _, SystemRandom};
use runx_contracts::views::LinkedClient;
use runx_contracts::{Actor, ActorProof, Answerers};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};
use tokio_tungstenite::tungstenite::Message;

use self::handler::Handler;
use self::notify::Notifier;

use crate::WorkspaceEnv;
use crate::adapters::mcp::{Control, ControlPort};
use crate::time::{iso8601_from_unix_millis, millis_of, wall_millis};

/// How long a code waits for its client.
pub const CODE_LIVES_MINUTES: i64 = 10;
/// How far the time a client signs a session's opening at may be from the
/// wall clock.
const SKEW_SECONDS: i64 = 60;
/// Crockford's base32, with no letters that read as digits.
const CODE_ALPHABET: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// The most a link's own files hold.
const FILE_MOST: u64 = 1 << 20;
/// The messages one session's client may have waiting for its server: one
/// more is answered busy, never queued.
const WAITING_EACH: usize = 64;
/// The sessions one client keeps open at once, a tab each and some to
/// spare: opening another closes its oldest.
const SESSIONS_EACH: usize = 8;
/// What may wait to be said: by the sessions to the handler, and by the
/// handler to the relay. Each waits for room, so none of it is dropped.
const SENDING: usize = 256;
/// The request frame names only these headers, and runx's answer gives back
/// only these, besides every `runx-` header.
const CARRIED_HEADERS: [&str; 2] = ["content-type", "mcp-session-id"];

/// This home's link: how its clients reach it, its id, runx's link key, and
/// the codes waiting for a client.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Link {
    #[serde(flatten)]
    carried: Carried,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    generation: Option<String>,
    home: String,
    /// runx's link key, ECDSA P-256 as base64url PKCS#8: it answers each
    /// client's link and signs each session's opening. Made with the first
    /// code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    #[serde(default)]
    codes: Vec<Code>,
}

impl Link {
    /// Whether `other` is this link still: reached the same way, as the same
    /// home, with the same key. Only its codes may differ.
    fn same(&self, other: &Self) -> bool {
        self.generation == other.generation
            && self.carried == other.carried
            && self.home == other.home
            && self.key == other.key
    }
}

impl Link {
    /// Whether its clients reach the home as `reach` says: served, at any
    /// address, or through this same relay.
    fn carries(&self, reach: &Reach) -> bool {
        match (&self.carried, reach) {
            (Carried::Served { .. }, Reach::Served(_)) => true,
            (Carried::Relay { relay, .. }, Reach::Relay(wanted)) => relay == wanted,
            _ => false,
        }
    }
}

/// How a home's clients reach it: through a relay it dials, with its secret
/// there, or served by runx itself at an address.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum Carried {
    Relay { relay: String, secret: String },
    Served { serve: String },
}

/// How a home's clients reach it, as its link says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    /// Through the relay at this address.
    Relay(String),
    /// Served by runx itself at this address.
    Served(String),
}

impl Reach {
    /// Its address: the relay's, or where runx serves it.
    #[must_use]
    pub fn address(&self) -> &str {
        match self {
            Self::Relay(address) | Self::Served(address) => address,
        }
    }
}

/// Where a code is issued for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Through {
    /// The relay at this address.
    Relay(String),
    /// runx itself, serving at this address.
    Serve(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Code {
    code: String,
    until: String,
}

/// A client linked to this home.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Client {
    id: String,
    name: String,
    /// Its public key, base64url SPKI, ECDSA P-256.
    key: String,
    /// The home's person it acts for.
    person: String,
    linked_at: String,
}

// Serialize CLI link retirement with all dependent service commits. Never
// hold this lock across an await or during notification delivery.
///
/// # Errors
///
/// Returns a filesystem error if the home cannot coordinate link changes.
pub fn lock_link(directory: &Path) -> Result<std::fs::File, String> {
    let file = lock_service(directory)?;
    recover_retirement(directory)?;
    Ok(file)
}

/// Service retirement must still be possible when a link file needs repair.
/// It serializes with transitions without reading or authorizing a link.
///
/// # Errors
/// Returns why the local transition lock could not be acquired.
pub fn lock_service(directory: &Path) -> Result<std::fs::File, String> {
    crate::private_file::ensure_private_directory(directory).map_err(|e| e.to_string())?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join("link.lock"))
        .map_err(|e| e.to_string())?;
    let acquire = || fs2::FileExt::lock_exclusive(&file);
    match tokio::runtime::Handle::try_current().map(|r| r.runtime_flavor()) {
        Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(acquire),
        Ok(_) => fs2::FileExt::try_lock_exclusive(&file),
        Err(_) => acquire(),
    }
    .map_err(|e| e.to_string())?;
    Ok(file)
}

pub use sign_in::BrowserPolicy;

/// The access configuration this process is ready to serve.
///
/// # Errors
///
/// Returns the local configuration fault before a transport is replaced.
pub fn link_policy(home: &WorkspaceEnv) -> Result<String, String> {
    BrowserPolicy::load(home).fingerprint()
}

fn link_path(home: &WorkspaceEnv) -> PathBuf {
    home.paths().home().join("link.json")
}

fn clients_path(home: &WorkspaceEnv) -> PathBuf {
    home.paths().home().join("clients.json")
}

/// What a served link keeps of its notifications.
fn notify_path(home: &WorkspaceEnv) -> PathBuf {
    home.paths().home().join("link-notify.json")
}

/// The link of a home unlinked whose relay hasn't been told to forget it
/// yet: kept so `runx unlink` can tell it again, and dialed by nothing.
fn forgetting_path(home: &WorkspaceEnv) -> PathBuf {
    home.paths().home().join("link-forgetting.json")
}

fn read<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>, String> {
    let Some(bytes) = crate::private_file::read_private(path, FILE_MOST)
        .map_err(|fault| format!("reading {}: {fault}", path.display()))?
    else {
        return Ok(None);
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| format!("reading {}: {error}", path.display()))
}

/// Write `value` to `path` for its user alone, whole or not at all.
fn write<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
    if bytes.len() as u64 > FILE_MOST {
        return Err(format!("{} exceeds the home file limit", path.display()));
    }
    crate::private_file::replace_private(path, &bytes)
        .map_err(|fault| format!("writing {}: {fault}", path.display()))
}

/// This home's link, its relay an address runx reaches, as one it links
/// to is: HTTPS, or HTTP on a loopback host, since the home's secret goes
/// to it.
fn read_link(home: &WorkspaceEnv) -> Result<Option<Link>, String> {
    let link: Option<Link> = read(&link_path(home))?;
    match link.as_ref().map(|link| &link.carried) {
        Some(Carried::Relay { relay, .. }) => {
            relay_address(relay)?;
        }
        Some(Carried::Served { serve }) => {
            served_address(serve)?;
        }
        None => {}
    }
    Ok(link)
}

/// `address` as one runx serves its link at: a host and port it can bind.
fn served_address(address: &str) -> Result<std::net::SocketAddr, String> {
    address.parse().map_err(|_| {
        format!("runx serves its link at a host and port, such as 127.0.0.1:47950, not {address}")
    })
}

/// `address` as a relay this home links to: what the hosted API's address
/// is held to, since the home's secret goes to it. Whether it's on a
/// loopback host too.
fn relay_address(address: &str) -> Result<(String, bool), String> {
    crate::hosted_api::hosted_address(address)
        .map_err(|why| format!("the relay {address} isn't one runx links to: {why}"))
}

fn read_clients(home: &WorkspaceEnv) -> Result<Vec<Client>, String> {
    Ok(read(&clients_path(home))?.unwrap_or_default())
}

/// The clients linked to this home.
///
/// # Errors
///
/// Returns why its clients couldn't be read.
pub fn linked_clients(home: &WorkspaceEnv) -> Result<Vec<LinkedClient>, String> {
    BrowserPolicy::load(home).linked_clients(home)
}

impl BrowserPolicy {
    /// Project clients using this service's immutable policy and live grants.
    ///
    /// # Errors
    /// Returns any error reading the link or saved enrollments.
    pub fn linked_clients(&self, home: &WorkspaceEnv) -> Result<Vec<LinkedClient>, String> {
        let guard = lock_link(home.paths().home())?;
        let sign_in = match read_link(home)? {
            Some(
                link @ Link {
                    carried: Carried::Served { .. },
                    ..
                },
            ) => self.projection(home, &link)?,
            _ => None,
        };
        let clients = match sign_in {
            Some(sign_in) => {
                drop(guard);
                sign_in.active_clients()
            }
            None => read_clients(home)?,
        };
        Ok(clients
            .into_iter()
            .map(|client| LinkedClient {
                id: client.id.into(),
                name: client.name.into(),
                linked_at: client.linked_at.into(),
            })
            .collect())
    }
}

/// How this home's clients reach it, when it's linked.
///
/// # Errors
///
/// Returns why its link couldn't be read.
pub fn reach(home: &WorkspaceEnv) -> Result<Option<Reach>, String> {
    Ok(read_link(home)?.map(|link| match link.carried {
        Carried::Relay { relay, .. } => Reach::Relay(relay),
        Carried::Served { serve } => Reach::Served(serve),
    }))
}

/// A code waiting for a client, and how the client reaches this home.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issued {
    pub code: Option<String>,
    pub reach: Reach,
    /// Why a relay the home left hasn't been told to forget it, if one
    /// hasn't: the next code or unlink tells it again.
    pub untold: Option<String>,
}

/// Make a code for a client to enter, good for `CODE_LIVES_MINUTES`:
/// served by runx at the address `through` names, or through the relay it
/// names, registering this home there the first time, or when it names
/// another; with nothing named, how the home is reached already, else
/// runx's own relay. The always-on runx serves the link, or tells its relay
/// the code's digest.
///
/// # Errors
///
/// Returns why the relay couldn't be reached or refused, the address isn't
/// one to serve at, or the link's file couldn't be written.
pub fn issue_code(
    home: &WorkspaceEnv,
    through: Option<&Through>,
    verify: impl FnOnce() -> Result<(), String>,
    prepare: impl FnOnce() -> Result<Option<Vec<crate::WorkspaceLocation>>, String>,
) -> Result<Issued, String> {
    let held = {
        let _guard = lock_link(home.paths().home())?;
        read_link(home)?
    };
    let wanted = match (through, &held) {
        (Some(Through::Serve(address)), _) => Reach::Served(served_address(address)?.to_string()),
        (Some(Through::Relay(address)), _) => Reach::Relay(relay_address(address)?.0),
        (None, Some(held)) => match &held.carried {
            Carried::Relay { relay, .. } => Reach::Relay(relay.clone()),
            Carried::Served { serve } => Reach::Served(serve.clone()),
        },
        (None, None) => Reach::Relay(
            crate::HostedApiEnvironment::resolve_unauthenticated(None, home.env(), home.cwd())
                .map_err(|error| error.to_string())?
                .base_url()
                .trim_end_matches('/')
                .to_owned(),
        ),
    };
    let managed = sign_in::SignIn::configured();
    if managed && !matches!(wanted, Reach::Served(_)) {
        return Err("Browser sign-in requires a served link. Use runx link --serve.".into());
    }
    // Relay registration can block. Recheck the exact local generation
    // (including pending codes) before committing after that network call.
    let before = held.clone();
    let (kept, left) = match held {
        Some(held) if held.carries(&wanted) => (Some(held), false),
        held => (None, held.is_some()),
    };
    let registering = kept.is_none() && matches!(wanted, Reach::Relay(_));
    if registering {
        // Never acquire another remote registration with a broken local
        // retry store. Give old retirements a chance to free space first.
        let _ = tell(home)?;
        let _guard = lock_link(home.paths().home())?;
        if read_link(home)? != before {
            return Err("The link changed. Try again.".to_owned());
        }
        let path = forgetting_path(home);
        let mut pending = read::<Vec<Link>>(&path)?.unwrap_or_default();
        if let Some(old) = before
            .as_ref()
            .filter(|link| matches!(link.carried, Carried::Relay { .. }))
        {
            pending.push(old.clone());
        }
        if serde_json::to_vec_pretty(&pending)
            .map_err(|e| e.to_string())?
            .len() as u64
            >= FILE_MOST
        {
            return Err("The relay retirement queue is full.".into());
        }
    }
    let mut link = match (kept, &wanted) {
        // Served at another address: the same home, its clients and codes.
        (Some(held), Reach::Served(serve)) => Link {
            generation: if matches!(&held.carried,Carried::Served {serve:old} if old==serve) {
                held.generation.clone()
            } else {
                Some(handler::mint("link")?)
            },
            carried: Carried::Served {
                serve: serve.clone(),
            },
            ..held
        },
        (Some(held), Reach::Relay(_)) => held,
        (None, Reach::Relay(relay)) => register(relay)?,
        (None, Reach::Served(serve)) => Link {
            carried: Carried::Served {
                serve: serve.clone(),
            },
            generation: None,
            home: handler::mint("h")?,
            key: None,
            codes: Vec::new(),
        },
    };
    // The list and transport have a single writer lock. Registration with
    // a remote relay is already complete and no network I/O occurs here.
    let guard = match lock_link(home.paths().home()) {
        Ok(guard) => guard,
        Err(why) if registering => return Err(abandon(home, &link, why)),
        Err(why) => return Err(why),
    };
    let mut publishing = false;
    let result = (|| {
        if read_link(home)? != before {
            return Err("The link changed. Try again.".to_owned());
        }
        if link.key.is_none() {
            link.key = Some(seal::SigningKey::generate()?);
        }
        if managed {
            let config =
                sign_in::SignIn::open(home, &link)?.ok_or("Browser sign-in is unavailable.")?;
            config.validate_grants()?;
        }
        let code = if managed {
            link.codes.clear();
            None
        } else {
            let now = wall_millis();
            link.codes
                .retain(|code| millis_of(&code.until).is_some_and(|until| until > now));
            let code = mint_code()?;
            link.codes.push(Code {
                code: code.clone(),
                until: iso8601_from_unix_millis(now + CODE_LIVES_MINUTES * 60_000),
            });
            Some(code)
        };
        let retired = before.as_ref().filter(|_| left);
        let workspace = prepare()?;
        publishing = true;
        commit_link(home, &link, retired.is_some(), verify, workspace)?;
        Ok(code)
    })();
    let code = match result {
        Ok(code) => code,
        Err(why) => {
            if registering
                && (!publishing || read_link(home)?.is_none_or(|active| !active.same(&link)))
            {
                let recorded = remember_at(home.paths().home(), link.clone());
                drop(guard);
                if recorded.is_err() {
                    return Err(abandon(home, &link, why));
                }
                let _ = tell(home);
            }
            return Err(why);
        }
    };
    drop(guard);
    let untold = tell(home).unwrap_or_else(Some);
    Ok(Issued {
        code,
        reach: wanted,
        untold,
    })
}

// Registration completed but the writer could not persist its cleanup.
// Never wait on a network request while holding the home lock.
fn abandon(home: &WorkspaceEnv, link: &Link, why: String) -> String {
    if let Err(remote) = forget(link) {
        let result = lock_link(home.paths().home())
            .and_then(|_guard| remember_at(home.paths().home(), link.clone()));
        if let Err(local) = result {
            return format!(
                "{why} Relay retirement failed ({remote}) and could not be recorded ({local})."
            );
        }
    }
    why
}

/// A changed workspace list is the final publication. Its staged file
/// remains present until the atomic rename. If no list changes, installation
/// of the new link is itself the decision. Recovery never infers success
/// from the absence of a client file.
#[derive(Serialize, Deserialize)]
struct Transition {
    prior: Option<Link>,
    retire: bool,
    workspace: bool,
    // The live queue starts with the abandoned registration. A successful
    // switch replaces it with the predecessor's retirement before publication.
    retry: bool,
}

fn list_stage(dir: &Path) -> PathBuf {
    dir.join("always-on/workspaces.link")
}

fn commit_link(
    home: &WorkspaceEnv,
    link: &Link,
    retire: bool,
    verify: impl FnOnce() -> Result<(), String>,
    workspace: Option<Vec<crate::WorkspaceLocation>>,
) -> Result<(), String> {
    let directory = home.paths().home();
    let path = link_path(home);
    let prior = read_link(home)?;
    if prior.is_none()
        && dependents(directory)
            .iter()
            .any(|file| file.try_exists().unwrap_or(true))
    {
        return Err(
            "The unlinked home still has clients. Run runx unlink before linking it.".into(),
        );
    }
    let stage = crate::private_file::staged_path(&path).map_err(|e| e.to_string())?;
    let result = (|| {
        write(&stage, link)?;
        if let Some(list) = &workspace {
            let bytes = serde_json::to_vec_pretty(list).map_err(|e| e.to_string())?;
            crate::private_file::replace_private(&list_stage(directory), &bytes)
                .map_err(|e| e.to_string())?;
        }
        verify()?;
        begin_transition(directory, prior, link, retire, workspace.is_some())?;
        std::fs::rename(&stage, &path).map_err(|e| e.to_string())?;
        crate::durable::sync_directory(directory).map_err(|e| e.to_string())?;
        if workspace.is_some() {
            publish_workspace(directory)?;
        }
        Ok(())
    })();
    let _ = remove(&stage);
    recover_retirement(directory)?;
    if result.is_err() && workspace.is_some() {
        let _ = remove(&list_stage(directory));
    }
    result
}

fn publish_workspace(directory: &Path) -> Result<(), String> {
    let dir = directory.join("always-on");
    std::fs::rename(list_stage(directory), dir.join("workspaces.json"))
        .map_err(|e| format!("publishing workspaces: {e}"))?;
    crate::durable::sync_directory(&dir).map_err(|e| e.to_string())
}

fn dependents(directory: &Path) -> [PathBuf; 3] {
    [
        directory.join("clients.json"),
        directory.join(sign_in::SAVED),
        directory.join("link-notify.json"),
    ]
}

fn begin_transition(
    directory: &Path,
    prior: Option<Link>,
    replacement: &Link,
    retire: bool,
    workspace: bool,
) -> Result<(), String> {
    let retries = directory.join("link-forgetting.json");
    if !retire && !workspace && prior.is_some() {
        return Ok(());
    }
    let retry = prior
        .as_ref()
        .filter(|old| retire && matches!(old.carried, Carried::Relay { .. }));
    let registered =
        (retire || prior.is_none()) && matches!(replacement.carried, Carried::Relay { .. });
    let switching = registered || retry.is_some();
    if switching {
        let mut success = read::<Vec<Link>>(&retries)?.unwrap_or_default();
        if registered {
            // Persist the obligation for an abandoned registration first.
            // If installing the success queue fails this is already correct.
            remember_at(directory, replacement.clone())?;
            success.retain(|item| !item.same(replacement));
        }
        if let Some(old) = retry
            && !success.iter().any(|item| item.same(old))
        {
            success.push(old.clone());
        }
        write(&retries.with_extension("next"), &success)?;
        let rollback = read::<Vec<Link>>(&retries)?.unwrap_or_default();
        write(&retries.with_extension("rollback"), &rollback)?;
    }
    let change = Transition {
        retry: switching,
        prior,
        retire,
        workspace,
    };
    if retire {
        for file in change.backups(directory) {
            match std::fs::symlink_metadata(file.with_extension("retiring")) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                _ => return Err("Previous link retirement is incomplete.".to_owned()),
            }
        }
    }
    let bytes = serde_json::to_vec(&change).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > FILE_MOST {
        return Err("Link transition exceeds the home file limit.".into());
    }
    crate::private_file::replace_private(&directory.join("link-retiring.json"), &bytes)
        .map_err(|e| e.to_string())?;
    // The retirement that accompanies a successful change must be
    // installed before the link or workspace can become authoritative.
    if change.retry {
        std::fs::rename(retries.with_extension("next"), &retries).map_err(|e| e.to_string())?;
    }
    for file in change.backups(directory) {
        match std::fs::symlink_metadata(&file) {
            Ok(info) if info.is_file() => {}
            Ok(_) => return Err(format!("{} is not a link file", file.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.to_string()),
        }
        std::fs::rename(&file, file.with_extension("retiring")).map_err(|e| e.to_string())?;
    }
    crate::durable::sync_directory(directory).map_err(|e| e.to_string())
}

impl Transition {
    fn backups(&self, directory: &Path) -> Vec<PathBuf> {
        if self.retire {
            dependents(directory).to_vec()
        } else {
            Vec::new()
        }
    }
}

fn recover_retirement(directory: &Path) -> Result<(), String> {
    let record = directory.join("link-retiring.json");
    let Some(change) = read::<Transition>(&record)? else {
        return Ok(());
    };
    let path = directory.join("link.json");
    let current = read::<Link>(&path)?;
    let staged = list_stage(directory);
    let restore = if change.workspace {
        staged.try_exists().map_err(|e| e.to_string())?
    } else {
        current == change.prior
    };
    if restore && current != change.prior {
        if let Some(old) = &change.prior {
            write(&path, old)?;
        } else {
            remove(&path)?;
        }
    }
    let retries = directory.join("link-forgetting.json");
    let rollback = retries.with_extension("rollback");
    for file in change.backups(directory) {
        let backup = file.with_extension("retiring");
        if restore {
            if backup.try_exists().map_err(|e| e.to_string())? {
                std::fs::rename(backup, &file).map_err(|e| e.to_string())?;
            }
        } else {
            remove(&backup)?;
        }
    }
    crate::durable::sync_directory(directory).map_err(|e| e.to_string())?;
    let next = retries.with_extension("next");
    if change.retry
        && restore
        && !next.try_exists().map_err(|e| e.to_string())?
        && rollback.try_exists().map_err(|e| e.to_string())?
    {
        // An absent next file proves installation. Restoring the queue
        // comes after the enrollment files, and is itself idempotent.
        std::fs::rename(&rollback, &retries).map_err(|e| e.to_string())?;
        crate::durable::sync_directory(directory).map_err(|e| e.to_string())?;
    }
    remove(&record)?;
    crate::durable::sync_directory(directory).map_err(|e| e.to_string())?;
    if change.retry {
        let _ = remove(&rollback);
        let _ = remove(&next);
    }
    if restore && change.workspace {
        remove(&staged)?;
    }
    Ok(())
}

/// Register this home with the relay at `relay`.
fn register(relay: &str) -> Result<Link, String> {
    #[derive(Deserialize)]
    struct Registered {
        home: String,
        secret: String,
    }
    let (_, local) = relay_address(relay)?;
    let transport = crate::hosted_api_transport(local).map_err(|error| error.to_string())?;
    let registered: Registered = crate::hosted_api::request::send_json(
        &transport,
        relay,
        "link_register",
        crate::HttpMethod::Post,
        "/link/homes",
        None,
        Some("{}".to_owned()),
    )
    .map_err(|error| format!("registering with {relay}: {error}"))?;
    Ok(Link {
        carried: Carried::Relay {
            relay: relay.to_owned(),
            secret: registered.secret,
        },
        generation: None,
        home: registered.home,
        key: None,
        codes: Vec::new(),
    })
}

/// Unlink this home: no client reaches it, nothing dials out, and its relay
/// forgets it, with what it kept of its clients for Cloud's own routes,
/// their keys among them. A relay that can't be told now is told by the
/// next code or unlink: why it couldn't be, if it couldn't.
///
/// # Errors
///
/// Returns why its link's files couldn't be changed.
pub fn unlink(home: &WorkspaceEnv) -> Result<Option<String>, String> {
    let _lock = lock_link(home.paths().home())?;
    unlink_locked(home)?;
    drop(_lock);
    Ok(tell(home).unwrap_or_else(Some))
}

fn remember_at(directory: &Path, link: Link) -> Result<(), String> {
    if !matches!(link.carried, Carried::Relay { .. }) {
        return Ok(());
    }
    let path = directory.join("link-forgetting.json");
    queue_retirement(&path, &path, &link)
}

fn queue_retirement(path: &Path, destination: &Path, link: &Link) -> Result<(), String> {
    let mut forgetting = read::<Vec<Link>>(path)?.unwrap_or_default();
    if !forgetting.iter().any(|kept| kept.same(link)) {
        forgetting.push(link.clone());
    }
    write(destination, &forgetting)
}

fn unlink_locked(home: &WorkspaceEnv) -> Result<(), String> {
    if let Some(link) = read_link(home)? {
        remember_at(home.paths().home(), link)?;
        remove(&link_path(home))?;
    }
    // Its clients, and what a served link told their browsers.
    for path in dependents(home.paths().home()) {
        remove(&path)?;
    }
    Ok(())
}

/// Tell each relay this home left to forget it, and keep each that couldn't
/// be told set aside: why not, if any couldn't.
fn tell(home: &WorkspaceEnv) -> Result<Option<String>, String> {
    let path = forgetting_path(home);
    let pending: Vec<Link> = {
        let _guard = lock_link(home.paths().home())?;
        read(&path)?.unwrap_or_default()
    };
    let mut untold = Vec::new();
    let mut forgotten = Vec::new();
    for link in pending {
        match forget(&link) {
            Ok(()) => forgotten.push(link),
            Err(why) => untold.push(why),
        }
    }
    if !forgotten.is_empty() {
        let _lock = lock_link(home.paths().home())?;
        let mut current: Vec<Link> = read(&path)?.unwrap_or_default();
        current.retain(|link| !forgotten.iter().any(|gone| gone.same(link)));
        if current.is_empty() {
            remove(&path)?;
        } else {
            write(&path, &current)?;
        }
    }
    Ok((!untold.is_empty()).then(|| untold.join("; ")))
}

/// Remove the file at `path`, if it's there.
fn remove(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("removing {}: {error}", path.display())),
    }
}

/// Tell `link`'s relay to forget its home, with the home's secret; a link
/// runx served has no one to tell.
fn forget(link: &Link) -> Result<(), String> {
    let Carried::Relay { relay, secret } = &link.carried else {
        return Ok(());
    };
    let (_, local) = relay_address(relay)?;
    let transport = crate::hosted_api_transport(local).map_err(|error| error.to_string())?;
    crate::hosted_api::request::send_json::<Value>(
        &transport,
        relay,
        "link_forget",
        crate::HttpMethod::Delete,
        &format!("/link/homes/{}", link.home),
        Some(secret),
        None,
    )
    .map(drop)
    .map_err(|error| format!("telling {relay} to forget this home: {error}"))
}

fn mint_code() -> Result<String, String> {
    let mut bytes = [0_u8; 12];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "no randomness for a code".to_owned())?;
    Ok(bytes
        .iter()
        .map(|byte| char::from(CODE_ALPHABET[usize::from(*byte) % CODE_ALPHABET.len()]))
        .collect())
}

fn digest(text: &str) -> String {
    let hash = ring::digest::digest(&ring::digest::SHA256, text.as_bytes());
    format!("sha256:{}", runx_contracts::hex_lower(hash.as_ref()))
}

/// How the link stands now, as the always-on runx last said: serving it, or
/// connected to its relay, since when, or why not.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkStanding {
    #[serde(default)]
    pub process: u32,
    #[serde(default)]
    pub generation: Option<String>,
    #[serde(default)]
    pub home: Option<String>,
    /// The access mode reported by the running service.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_sign_in: Option<bool>,
    /// The address of the link it says this of: its relay's, or where runx
    /// serves it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connected_since: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

impl LinkStanding {
    /// Only the handler for the currently served home can acknowledge a link.
    pub fn current(&self, workspace: &WorkspaceEnv, process: u32) -> bool {
        self.process == process
            && matches!(read_link(workspace), Ok(Some(link)) if self.home.as_ref() == Some(&link.home) && self.generation == link.generation)
    }
}

/// The home's person a linked client acts for.
pub type HomePerson = Arc<dyn Fn() -> Result<Actor, String> + Send + Sync>;

/// What the link says each time how it stands changes, as the always-on logs
/// it: serving, connected, or why not.
pub type LinkTold = Arc<dyn Fn(&str) + Send + Sync>;

/// One thing waiting on the person, as the link's notifier hears of it: its
/// notice id and its kind, and nothing of what it is.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Attention {
    pub notice: String,
    pub kind: NoticeKind,
}

/// What kind of thing waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    /// A run waits on the person's answer.
    Waits,
    /// A loop proposes something.
    Proposal,
    /// A loop fails, or runx paused it for its failures.
    Failing,
}

/// What waits on the person in `today`, as the home announces it: each
/// run's requests, each proposal, and each loop failing or paused for its
/// failures, by its notice alone.
#[must_use]
pub fn attention(today: &runx_contracts::views::TodayView) -> Vec<Attention> {
    let waits = today.waiting.iter().flat_map(|run| {
        run.requests
            .iter()
            .map(|request| (&request.notice, NoticeKind::Waits))
    });
    let proposals = today
        .proposals
        .iter()
        .map(|proposal| (&proposal.notice, NoticeKind::Proposal));
    let failing = today
        .failing
        .iter()
        .map(|failing| (&failing.notice, NoticeKind::Failing));
    waits
        .chain(proposals)
        .chain(failing)
        .map(|(notice, kind)| Attention {
            notice: notice.to_string(),
            kind,
        })
        .collect()
}

/// What waits on the person now, once the always-on has said: none until
/// then, so the notifier never hears an empty set that isn't so.
type Attending = Arc<std::sync::Mutex<Option<Vec<Attention>>>>;

/// The link the always-on runx holds: served at its address, or one
/// connection to its relay, and a session of its control server for each
/// client's.
#[derive(Clone)]
pub struct LinkHolder {
    kick: Arc<Notify>,
    attending: Attending,
}

impl LinkHolder {
    /// Something changed here: the link reads its file again, telling the
    /// relay any new code, and a connection that failed is tried again now.
    pub fn kick(&self) {
        self.kick.notify_one();
    }

    /// What waits on the person now. The notifier hears it when it changes,
    /// and again each time the link is held anew.
    pub fn attend(&self, mut waiting: Vec<Attention>) {
        waiting.sort();
        waiting.dedup();
        let mut attending = self
            .attending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if attending.as_ref() != Some(&waiting) {
            *attending = Some(waiting);
            self.kick.notify_one();
        }
    }
}

/// One file of the app runx serves at `/app/`: its path within the app, such
/// as `index.html` or `assets/index-…js`, and its bytes.
#[derive(Clone, Copy, Debug)]
pub struct AppFile {
    pub path: &'static str,
    pub bytes: &'static [u8],
}

/// The app runx serves, as the binary carries it; none when it was built
/// without one.
pub type App = &'static [AppFile];

/// Hold `home`'s link on the port's runtime, how it stands written to
/// `standing`, serving `app` and each client's session `port`'s control
/// server as `person`, the person the client acts for.
#[must_use]
pub fn hold(
    port: &ControlPort,
    home: WorkspaceEnv,
    standing: PathBuf,
    person: HomePerson,
    told: LinkTold,
    app: App,
    policy: BrowserPolicy,
) -> LinkHolder {
    let kick = Arc::new(Notify::new());
    let woken = Arc::clone(&kick);
    let attending = Attending::default();
    let control = port.control.clone();
    let attended = Arc::clone(&attending);
    port.port.handle.spawn(async move {
        let link = Linked {
            policy,
            home,
            standing,
            app,
            person,
            control,
            attending: attended,
            told,
            last_told: Arc::default(),
        };
        let mut wait = Duration::from_secs(1);
        let mut notifier: Option<Arc<Notifier>> = None;
        loop {
            let held = match lock_link(link.home.paths().home())
                .and_then(|_guard| read_link(&link.home))
            {
                Ok(Some(held)) => held,
                Ok(None) => {
                    let _ = std::fs::remove_file(&link.standing);
                    woken.notified().await;
                    continue;
                }
                Err(why) => {
                    link.stands(None, None, Some(why));
                    woken.notified().await;
                    continue;
                }
            };
            if matches!(held.carried, Carried::Relay { .. }) && sign_in::SignIn::configured() {
                link.stands(
                    Some(&held),
                    None,
                    Some("Browser sign-in requires a served link.".to_owned()),
                );
                woken.notified().await;
                continue;
            }
            // A reconnect does not change who owns in-flight push deliveries.
            let owner = notifier
                .take()
                .filter(|owner| owner.bound.same(&held))
                .unwrap_or_else(|| Notifier::new(notify_path(&link.home), &held));
            let held_until = match &held.carried {
                Carried::Relay { relay, secret } => {
                    link.connect(&held, relay, secret, &woken, Arc::clone(&owner))
                        .await
                }
                Carried::Served { serve } => {
                    link.serve_at(&held, serve, &woken, Arc::clone(&owner))
                        .await
                }
            };
            notifier = Some(owner);
            match held_until {
                Ok(()) => wait = Duration::from_secs(1),
                Err(why) => {
                    link.stands(Some(&held), None, Some(why));
                    // Tried again sooner when something changes here.
                    let _ = tokio::time::timeout(wait, woken.notified()).await;
                    wait = (wait * 2).min(Duration::from_secs(60));
                }
            }
        }
    });
    LinkHolder { kick, attending }
}

/// The link being held: its home, where how it stands is written, the app it
/// serves, the person its clients act for, the control server their sessions
/// reach, and the notifier that tells the person what waits.
#[derive(Clone)]
struct Linked {
    policy: BrowserPolicy,
    home: WorkspaceEnv,
    standing: PathBuf,
    app: App,
    person: HomePerson,
    control: Control,
    attending: Attending,
    told: LinkTold,
    /// What it last said, so it says each change once.
    last_told: Arc<std::sync::Mutex<Option<String>>>,
}

impl Linked {
    /// How the link `carried` stands, written for runx's words to read, and
    /// said once each time it changes.
    fn stands(&self, bound: Option<&Link>, connected_since: Option<String>, why: Option<String>) {
        let carried = bound.map(|link| &link.carried);
        let line = match (carried, &why) {
            (Some(Carried::Served { serve }), None) => format!("serving its link at {serve}"),
            (Some(Carried::Served { serve }), Some(why)) => {
                format!("can't serve its link at {serve}: {why}")
            }
            (Some(Carried::Relay { relay, .. }), None) => format!("connected to its relay {relay}"),
            (Some(Carried::Relay { relay, .. }), Some(why)) => {
                format!("not connected to its relay {relay}: {why}")
            }
            (None, Some(why)) => format!("can't read its link: {why}"),
            (None, None) => String::new(),
        };
        let _ = write(
            &self.standing,
            &LinkStanding {
                process: std::process::id(),
                generation: bound.and_then(|link| link.generation.clone()),
                home: bound.map(|link| link.home.clone()),
                browser_sign_in: carried.map(|_| sign_in::SignIn::configured()),
                at: carried.map(|carried| match carried {
                    Carried::Relay { relay, .. } => relay.clone(),
                    Carried::Served { serve } => serve.clone(),
                }),
                connected_since,
                why,
            },
        );
        self.say(line);
    }

    /// Say `line`, unless it was the last thing said.
    fn say(&self, line: String) {
        let mut last = self
            .last_told
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !line.is_empty() && last.as_deref() != Some(line.as_str()) {
            (self.told)(&line);
            *last = Some(line);
        }
    }

    /// Whether `link` is still this home's link, and the notifier told what
    /// waits if that changed since `announced`.
    async fn still(
        &self,
        link: &Link,
        handler: &Handler,
        announced: &mut Option<Vec<Attention>>,
    ) -> bool {
        let current = lock_link(self.home.paths().home()).and_then(|_guard| read_link(&self.home));
        if !matches!(current, Ok(Some(now)) if now.same(link)) {
            return false;
        }
        let waiting = self
            .attending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(waiting) = waiting
            && announced.as_ref() != Some(&waiting)
        {
            if let Err(why) = handler.notifier.attention(waiting.clone()).await {
                self.say(format!("telling its browsers what waits: {why}"));
            }
            *announced = Some(waiting);
        }
        true
    }

    /// Serve the link at `address`, until it changes: the app runx carries,
    /// linking, and each client's sessions.
    async fn serve_at(
        &self,
        link: &Link,
        address: &str,
        woken: &Notify,
        notifier: Arc<Notifier>,
    ) -> Result<(), String> {
        let listener = tokio::net::TcpListener::bind(address)
            .await
            .map_err(|error| error.to_string())?;
        let handler = Handler::new(self.clone(), link, self.app, notifier);
        let accepting = tokio::spawn(Arc::clone(&handler).accept(listener));
        let since = iso8601_from_unix_millis(wall_millis());
        let refusal = handler.configuration_error();
        self.stands(Some(link), refusal.is_none().then_some(since), refusal);
        let mut announced = None;
        while self.still(link, &handler, &mut announced).await {
            woken.notified().await;
        }
        accepting.abort();
        let _ = accepting.await;
        handler.close_all();
        Ok(())
    }

    /// One connection to the relay, until it ends or the link changes: each
    /// code's digest told to it, and each request it carries answered by the
    /// handler, as frames.
    async fn connect(
        &self,
        link: &Link,
        relay: &str,
        secret: &str,
        woken: &Notify,
        notifier: Arc<Notifier>,
    ) -> Result<(), String> {
        let address = format!(
            "{}/link/homes/{}",
            relay
                .replacen("https://", "wss://", 1)
                .replacen("http://", "ws://", 1),
            link.home
        );
        let mut request =
            tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(
                address.as_str(),
            )
            .map_err(|error| format!("{address}: {error}"))?;
        request.headers_mut().insert(
            "authorization",
            format!("Bearer {secret}")
                .parse()
                .map_err(|_| "its secret isn't a header".to_owned())?,
        );
        let (socket, _) = tokio_tungstenite::connect_async(request)
            .await
            .map_err(|error| format!("reaching {relay}: {error}"))?;
        self.stands(
            Some(link),
            Some(iso8601_from_unix_millis(wall_millis())),
            None,
        );
        let handler = Handler::new(self.clone(), link, self.app, notifier);
        let (mut out, mut incoming) = socket.split();
        let (sends, mut sending) = mpsc::channel::<Value>(SENDING);
        let answering = Answering::default();
        let mut told = BTreeSet::new();
        let mut announced = None;
        let ended = loop {
            if !self.still(link, &handler, &mut announced).await {
                break Ok(());
            }
            // Every live code the relay hasn't heard of.
            let codes = read_link(&self.home)
                .ok()
                .flatten()
                .map(|now| now.codes)
                .unwrap_or_default();
            for code in codes {
                if told.insert(code.code.clone())
                    && let Err(error) = out
                        .send(Message::text(
                            json!({"code": digest(&code.code), "until": code.until}).to_string(),
                        ))
                        .await
                {
                    return Err(error.to_string());
                }
            }
            tokio::select! {
                () = woken.notified() => {}
                said = sending.recv() => {
                    if let Some(frame) = said
                        && let Err(error) = out.send(Message::text(frame.to_string())).await
                    {
                        break Err(error.to_string());
                    }
                }
                frame = incoming.next() => {
                    let frame = match frame {
                        Some(Ok(Message::Text(text))) => text,
                        Some(Ok(Message::Close(_))) | None => break Err("the relay closed the connection".to_owned()),
                        Some(Ok(_)) => continue,
                        Some(Err(error)) => break Err(error.to_string()),
                    };
                    let Ok(frame) = serde_json::from_str::<Value>(&frame) else { continue };
                    answering.take(&handler, &frame, &sends);
                }
            }
        };
        answering.cancel_all();
        handler.close_all();
        ended
    }

    /// Serve session `session` for `client`: its control server over an
    /// admitted queue, each response said through `sends` as the
    /// session's.
    fn serve(
        &self,
        session: String,
        client: &Client,
        sends: mpsc::Sender<Value>,
        handler: std::sync::Weak<Handler>,
    ) -> mpsc::Sender<(String, Option<String>)> {
        use rmcp::ServiceExt as _;
        let server = self.control.session(Answerers {
            person: Some(Actor::Person {
                id: client.person.as_str().into(),
                client: client.id.as_str().into(),
                proof: ActorProof::ClientKey,
            }),
            agent: Actor::Agent {
                client: client.id.as_str().into(),
                proof: ActorProof::ClientKey,
            },
        });
        let (to_server, mut queued) = mpsc::channel::<(String, Option<String>)>(WAITING_EACH);
        let receiving = session.clone();
        // The control server pulls from this queue directly. Admission and
        // transfer happen in the same poll, with no intermediate byte pipe.
        let incoming = futures_util::stream::poll_fn(move |cx| {
            use std::task::Poll;
            let (text, ticket) = match queued.poll_recv(cx) {
                Poll::Ready(Some(item)) => item,
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Pending => return Poll::Pending,
            };
            let Some(owner) = handler.upgrade() else {
                return Poll::Ready(None);
            };
            let message =
                serde_json::from_str::<rmcp::service::RxJsonRpcMessage<rmcp::RoleServer>>(&text)
                    .ok();
            if !owner.session_admitted(&receiving, ticket.as_deref()) {
                owner.close(&receiving);
                return Poll::Ready(None);
            }
            Poll::Ready(message)
        });
        let outgoing = futures_util::sink::unfold(
            (sends.clone(), session.clone()),
            |(send, id), message: rmcp::service::TxJsonRpcMessage<rmcp::RoleServer>| async move {
                send.send(json!({"session": id, "message": message}))
                    .await?;
                Ok::<_, mpsc::error::SendError<Value>>((send, id))
            },
        );
        tokio::spawn(async move {
            if let Ok(running) = server.serve((Box::pin(outgoing), incoming)).await {
                let _ = running.waiting().await;
            }
            let _ = sends.send(json!({"close": session})).await;
        });
        to_server
    }
}

/// The relay's requests being answered on one connection, by their number,
/// so one the relay cancels stops.
#[derive(Default)]
struct Answering(Arc<std::sync::Mutex<BTreeMap<u64, tokio::task::AbortHandle>>>);

impl Answering {
    fn held(&self) -> std::sync::MutexGuard<'_, BTreeMap<u64, tokio::task::AbortHandle>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Take one frame from the relay: a request, answered by `handler` as
    /// frames said through `sends`, or a request's cancel.
    fn take(&self, handler: &Arc<Handler>, frame: &Value, sends: &mpsc::Sender<Value>) {
        if let Some(cancelled) = frame.get("cancel").and_then(Value::as_u64) {
            if let Some(answering) = self.held().remove(&cancelled) {
                answering.abort();
            }
            return;
        }
        let Some(number) = frame.get("request").and_then(Value::as_u64) else {
            return;
        };
        let (handler, sends, held) = (Arc::clone(handler), sends.clone(), Arc::clone(&self.0));
        let request = tunnel_request(frame);
        let task = tokio::spawn(async move {
            let response = match request {
                Ok(request) => handler.answer(request).await,
                Err(refused) => refused,
            };
            let _ = answer_frames(number, response, &sends).await;
            held.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&number);
        });
        self.held().insert(number, task.abort_handle());
    }

    /// Stop every request still being answered, as the connection ends.
    fn cancel_all(&self) {
        for (_, answering) in std::mem::take(&mut *self.held()) {
            answering.abort();
        }
    }
}

/// The request a relay's frame carries: its method, path, the headers it may
/// carry, and its body, held to the size a served request is.
fn tunnel_request(
    frame: &Value,
) -> Result<http::Request<bytes::Bytes>, http::Response<handler::Body>> {
    let text = |key: &str| frame.get(key).and_then(Value::as_str).unwrap_or_default();
    let refused = || {
        handler::error_response(
            http::StatusCode::BAD_REQUEST,
            "link_frame_invalid",
            "a request frame names its method, its path under /link/, and its body in base64url",
        )
    };
    let method = http::Method::from_bytes(text("method").as_bytes()).map_err(|_| refused())?;
    let path = text("path");
    if !path.starts_with("/link/") {
        return Err(refused());
    }
    let body = match frame.get("body").and_then(Value::as_str) {
        Some(body) => seal::decode(body).ok_or_else(refused)?,
        None => Vec::new(),
    };
    let most = handler::most(&method, path);
    if body.len() > most {
        return Err(handler::too_large(most));
    }
    let mut request = http::Request::builder().method(method).uri(path);
    if let Some(headers) = frame.get("headers").and_then(Value::as_object) {
        for (name, value) in headers {
            let name = name.to_ascii_lowercase();
            if let Some(value) = value.as_str()
                && carried(&name)
            {
                request = request.header(name, value);
            }
        }
    }
    request
        .body(bytes::Bytes::from(body))
        .map_err(|_| refused())
}

/// Whether a header goes through the relay: the few a link request needs.
fn carried(name: &str) -> bool {
    CARRIED_HEADERS.contains(&name) || name.starts_with("runx-")
}

/// Say `response` to request `number` through `sends`: whole, or as a
/// stream, its head, each piece as written, and its end.
async fn answer_frames(
    number: u64,
    response: http::Response<handler::Body>,
    sends: &mpsc::Sender<Value>,
) -> Result<(), mpsc::error::SendError<Value>> {
    use http_body_util::BodyExt as _;
    let (parts, mut body) = response.into_parts();
    let headers = parts
        .headers
        .iter()
        .filter(|(name, _)| carried(name.as_str()))
        .filter_map(|(name, value)| Some((name.as_str().to_owned(), json!(value.to_str().ok()?))))
        .collect::<serde_json::Map<_, _>>();
    let streamed = parts
        .headers
        .get("content-type")
        .is_some_and(|kind| kind.as_bytes().starts_with(b"text/event-stream"));
    let status = parts.status.as_u16();
    if !streamed {
        let body = body
            .collect()
            .await
            .map(|whole| whole.to_bytes())
            .unwrap_or_default();
        return sends
            .send(json!({"response": number, "status": status, "headers": headers, "body": seal::encode(&body)}))
            .await;
    }
    sends
        .send(json!({"response": number, "status": status, "headers": headers, "stream": true}))
        .await?;
    while let Some(Ok(piece)) = body.frame().await {
        if let Ok(data) = piece.into_data() {
            sends
                .send(json!({"data": number, "body": seal::encode(&data)}))
                .await?;
        }
    }
    sends.send(json!({"end": number})).await
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::relay_address;

    /// The request a relay at `listener` hears next, answered `{}`.
    fn hear(listener: std::net::TcpListener) -> std::thread::JoinHandle<std::io::Result<String>> {
        use std::io::{Read as _, Write as _};
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept()?;
            let mut request = vec![0_u8; 4096];
            let read = stream.read(&mut request)?;
            stream.write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
            )?;
            Ok(String::from_utf8_lossy(&request[..read]).into_owned())
        })
    }

    fn relayed(relay: &str, home: &str) -> super::Link {
        super::Link {
            carried: super::Carried::Relay {
                relay: relay.to_owned(),
                secret: format!("secret-{home}"),
            },
            generation: None,
            home: home.to_owned(),
            key: None,
            codes: Vec::new(),
        }
    }

    #[test]
    fn a_returning_address_retires_the_old_handler_and_only_publishes_after_commit()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let home = crate::WorkspaceEnv::from_admitted(BTreeMap::from([
            (
                "RUNX_HOME".to_owned(),
                root.path().join("home").display().to_string(),
            ),
            ("RUNX_CWD".to_owned(), root.path().display().to_string()),
        ]))?;
        let issue = |port: u16| {
            let address = format!("127.0.0.1:{port}");
            super::issue_code(
                &home,
                Some(&super::Through::Serve(address.clone())),
                || Ok(()),
                || Ok(None),
            )
        };
        issue(47950)?;
        let old = super::read_link(&home)?.ok_or("first")?;
        issue(47951)?;
        issue(47950)?;
        let new = super::read_link(&home)?.ok_or("last")?;
        assert_eq!(old.home, new.home);
        assert_eq!(old.key, new.key);
        assert!(!old.same(&new));
        assert!(super::issue_code(&home, None, || Err("retired".into()), || Ok(None)).is_err());
        assert_eq!(super::read_link(&home)?, Some(new));
        std::fs::write(super::forgetting_path(&home), b"unreadable queue")?;
        let issued = super::issue_code(&home, None, || Ok(()), || Ok(None))?;
        assert!(issued.untold.is_some());
        assert!(issued.code.is_some());
        Ok(())
    }

    #[test]
    fn failed_workspace_commit_restores_transport_and_enrollments()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let home = crate::WorkspaceEnv::from_admitted(BTreeMap::from([
            (
                "RUNX_HOME".into(),
                root.path().join("home").display().to_string(),
            ),
            ("RUNX_CWD".into(), root.path().display().to_string()),
        ]))?;
        let old = relayed("http://127.0.0.1:9", "original");
        let _guard = super::lock_link(home.paths().home())?;
        super::write(&super::link_path(&home), &old)?;
        for file in super::dependents(home.paths().home()) {
            super::write(&file, &"enrollment")?;
        }
        let new = relayed("http://127.0.0.1:10", "replacement");
        std::fs::create_dir_all(home.paths().home().join("always-on/workspaces.json"))?;
        let result = super::commit_link(&home, &new, true, || Ok(()), Some(vec![home.location()]));
        assert!(result.is_err());
        assert_eq!(super::read_link(&home)?, Some(old));
        assert_eq!(
            super::read::<Vec<super::Link>>(&super::forgetting_path(&home))?,
            Some(vec![new])
        );
        for file in super::dependents(home.paths().home()) {
            assert_eq!(super::read::<String>(&file)?.as_deref(), Some("enrollment"));
        }
        Ok(())
    }

    #[test]
    fn an_oversized_retirement_never_displaces_the_readable_queue()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        let path = dir.join("link-forgetting.json");
        let mut kept = relayed("http://127.0.0.1:9", "kept");
        let length = serde_json::to_vec_pretty(&[&kept])?.len();
        kept.home
            .push_str(&"x".repeat(usize::try_from(super::FILE_MOST)? - length));
        super::remember_at(dir, kept.clone())?;
        let next = relayed("http://127.0.0.1:9", "next");
        assert!(super::remember_at(dir, next.clone()).is_err());
        assert!(
            super::begin_transition(
                dir,
                Some(next.clone()),
                &relayed("http://127.0.0.1:10", "new"),
                true,
                false
            )
            .is_err()
        );
        assert!(!dir.join("link-retiring.json").exists());
        assert_eq!(super::read::<Vec<super::Link>>(&path)?, Some(vec![kept]));
        Ok(())
    }

    #[test]
    fn interrupted_replacement_recovers_from_the_committed_link()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        let old = relayed("http://127.0.0.1:9", "old");
        let new = relayed("http://127.0.0.1:10", "new");
        let path = dir.join("link.json");
        super::write(&path, &old)?;
        for file in super::dependents(dir) {
            super::write(&file, &"kept")?;
        }
        {
            let _guard = super::lock_link(dir)?;
            let abandoned = relayed("http://127.0.0.1:10", "abandoned");
            super::begin_transition(dir, Some(old.clone()), &abandoned, true, false)?;
        }
        {
            let _guard = super::lock_link(dir)?;
            for file in super::dependents(dir) {
                assert_eq!(super::read::<String>(&file)?.as_deref(), Some("kept"));
            }
            super::begin_transition(dir, Some(old.clone()), &new, true, false)?;
            super::write(&path, &new)?;
        }
        let _guard = super::lock_link(dir)?;
        assert!(
            super::dependents(dir)
                .iter()
                .all(|f| !f.exists() && !f.with_extension("retiring").exists())
        );
        assert_eq!(
            super::read::<Vec<super::Link>>(&dir.join("link-forgetting.json"))?,
            Some(vec![relayed("http://127.0.0.1:10", "abandoned"), old])
        );
        assert_eq!(super::read::<super::Link>(&path)?, Some(new));
        Ok(())
    }

    #[test]
    fn the_workspace_rename_decides_an_interrupted_link_change()
    -> Result<(), Box<dyn std::error::Error>> {
        const STEP: &str = "RUNX_TEST_INTERRUPTED_LINK_STEP";
        #[expect(
            clippy::disallowed_methods,
            reason = "only the isolated child exits at an injected commit boundary"
        )]
        let step = std::env::var(STEP);
        if let Ok(point) = step {
            let point = point.parse::<u8>()?;
            let dir = std::env::current_dir()?;
            let _guard = super::lock_link(&dir)?;
            let path = dir.join("link.json");
            let old = relayed("http://127.0.0.1:9", "old");
            assert_eq!(super::read::<super::Link>(&path)?, Some(old.clone()));
            super::write(&super::list_stage(&dir), &vec!["after"])?;
            super::begin_transition(
                &dir,
                Some(old),
                &relayed("http://127.0.0.1:10", "new"),
                true,
                true,
            )?;
            if point >= 1 {
                super::write(&path, &relayed("http://127.0.0.1:10", "new"))?;
            }
            if point >= 2 {
                super::publish_workspace(&dir)?;
            }
            // No Rust unwinding or rollback. The next process recovers.
            std::process::exit(72);
        }
        for point in 0..=2 {
            let root = tempfile::tempdir()?;
            let dir = root.path();
            std::fs::create_dir(dir.join("always-on"))?;
            let old = relayed("http://127.0.0.1:9", "old");
            let new = relayed("http://127.0.0.1:10", "new");
            let path = dir.join("link.json");
            let workspace = dir.join("always-on/workspaces.json");
            let client = dir.join("clients.json");
            super::write(&path, &old)?;
            super::write(&client, &"first")?;
            super::write(&workspace, &vec!["before"])?;
            let status = std::process::Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "link::tests::the_workspace_rename_decides_an_interrupted_link_change",
                ])
                .env(STEP, point.to_string())
                .current_dir(dir)
                .status()?;
            assert_eq!(status.code(), Some(72));
            let _guard = super::lock_link(dir)?;
            let committed = point == 2;
            assert_eq!(
                super::read::<super::Link>(&path)?,
                Some(if committed { new.clone() } else { old.clone() })
            );
            assert_eq!(
                super::read::<Vec<String>>(&workspace)?.ok_or("list")?,
                vec![if committed { "after" } else { "before" }]
            );
            assert_eq!(client.exists(), !committed);
            assert_eq!(
                super::read::<Vec<super::Link>>(&dir.join("link-forgetting.json"))?,
                Some(vec![if committed { old } else { new }])
            );
        }
        Ok(())
    }

    /// Unlinking tells the relay to forget the home, with its secret, and
    /// lets go of its link once it did; a relay that can't be told keeps its
    /// link set aside, dialed by nothing, for each later unlink to tell it
    /// until it's told. A home that comes to be served lets its relay go the
    /// same way.
    #[test]
    fn unlinking_tells_the_relay_to_forget_the_home_until_it_did()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let home = crate::WorkspaceEnv::from_admitted(BTreeMap::from([
            (
                "RUNX_HOME".to_owned(),
                root.path().join("home").display().to_string(),
            ),
            ("RUNX_CWD".to_owned(), root.path().display().to_string()),
        ]))?;
        std::fs::create_dir_all(home.paths().home())?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let relay = format!("http://{}", listener.local_addr()?);
        super::write(&super::link_path(&home), &relayed(&relay, "h_1"))?;
        let heard = hear(listener.try_clone()?);
        assert_eq!(super::unlink(&home)?, None);
        let request = heard.join().map_err(|_| "the relay")??;
        assert!(request.starts_with("DELETE /link/homes/h_1 "), "{request}");
        assert!(
            request
                .to_lowercase()
                .contains("authorization: bearer secret-h_1")
        );
        assert!(!super::link_path(&home).exists());
        assert!(!super::forgetting_path(&home).exists());

        // A relay gone: the link is set aside, and nothing dials it.
        let gone = format!(
            "http://{}",
            std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?
        );
        super::write(&super::link_path(&home), &relayed(&gone, "h_2"))?;
        assert!(super::unlink(&home)?.is_some_and(|why| why.contains(&gone)));
        assert!(!super::link_path(&home).exists());
        assert!(super::reach(&home)?.is_none());

        // Served now: the relay it was linked through is told, its clients
        // let go, and the relay set aside before stays set aside.
        super::write(&super::link_path(&home), &relayed(&relay, "h_3"))?;
        std::fs::write(super::clients_path(&home), "{}")?;
        let heard = hear(listener.try_clone()?);
        let issued = super::issue_code(
            &home,
            Some(&super::Through::Serve("127.0.0.1:47950".to_owned())),
            || Ok(()),
            || Ok(None),
        )?;
        let request = heard.join().map_err(|_| "the relay")??;
        assert!(request.starts_with("DELETE /link/homes/h_3 "), "{request}");
        assert!(issued.untold.is_some_and(|why| why.contains(&gone)));
        assert_eq!(
            super::reach(&home)?,
            Some(super::Reach::Served("127.0.0.1:47950".to_owned()))
        );
        assert!(!super::clients_path(&home).exists());
        let set_aside: Vec<super::Link> =
            super::read(&super::forgetting_path(&home))?.unwrap_or_default();
        assert_eq!(
            set_aside
                .iter()
                .map(|link| link.home.as_str())
                .collect::<Vec<_>>(),
            ["h_2"]
        );
        Ok(())
    }

    /// A relay is linked to only where the home's secret travels sealed:
    /// HTTPS, or HTTP on a loopback host, never plain HTTP across a network,
    /// and never an address carrying credentials.
    #[test]
    fn a_relay_is_an_https_address_or_a_loopback_one() {
        assert_eq!(
            relay_address("https://relay.example/").ok(),
            Some(("https://relay.example".to_owned(), false))
        );
        assert_eq!(
            relay_address("http://127.0.0.1:8787").ok(),
            Some(("http://127.0.0.1:8787".to_owned(), true))
        );
        for refused in [
            "http://relay.example",
            "ws://relay.example",
            "https://user:secret@relay.example",
            "relay.example",
        ] {
            assert!(relay_address(refused).is_err(), "{refused}");
        }
    }
}
