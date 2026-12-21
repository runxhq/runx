//! What the link tells the person while the app is closed
//! (`docs/link.md`, "Notifications"): the home's push key, each linked
//! browser's subscription, the person's choices and what each notice was
//! told, kept in `<home>/link-notify.json`. A notice that comes to wait
//! starts a hold; when it ends, what still waits, wasn't told and wasn't
//! shown goes to each browser as one notification that names none of it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::push::{PushKey, Pushed, Subscription, is_push_service, send};
use super::sign_in::{BROWSER_CLIENT, SignIn};
use super::{Attention, Client, NoticeKind, read, write};
use crate::time::{iso8601_from_unix_millis, millis_of, wall_millis};

/// How long a new notice waits before it's told, so an open app shows it
/// first and a burst goes as one.
const HOLD: Duration = Duration::from_secs(120);
/// The browsers one home's notifications reach.
const BROWSERS_EACH: usize = 16;
/// How soon after one a test may be sent again.
const TEST_EVERY_MILLIS: i64 = 10_000;
/// How long a notice the app showed is kept as shown, as the app may show it
/// before runx's own set carries it.
const SHOWN_KEPT_MILLIS: i64 = 86_400_000;
/// The most notices one `shown` names.
const SHOWN_MOST: usize = 500;

/// What the home keeps of its notifications.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Kept {
    /// The push key, made the first time it's asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    #[serde(default)]
    on: Choices,
    #[serde(default)]
    browsers: Vec<Browser>,
    /// Each notice told or shown, by its id.
    #[serde(default)]
    told: BTreeMap<String, Told>,
}

/// What the person is told of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Choices {
    pub(crate) waits: bool,
    pub(crate) failing: bool,
}

impl Default for Choices {
    fn default() -> Self {
        Self {
            waits: true,
            failing: true,
        }
    }
}

/// A linked browser told of what waits, by its client.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Browser {
    client: String,
    endpoint: String,
    p256dh: String,
    auth: String,
    since: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last: Option<Delivery>,
}

/// How the last push to a browser went.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Delivery {
    at: String,
    ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    why: Option<String>,
}

/// When a notice was pushed, and when the app showed it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Told {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    push: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shown: Option<String>,
}

/// A refusal, as a notification method answers it: its code and words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Refused {
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

fn refused(code: &'static str, message: impl Into<String>) -> Refused {
    Refused {
        code,
        message: message.into(),
    }
}

fn managed_browser(client: &str) -> bool {
    client.starts_with(BROWSER_CLIENT)
}

/// The link's notifier: the home's file, the set that waits now, and
/// the hold, if one is running. Its work goes one step after another, so
/// what was told is never read and written by two at once.
pub(crate) struct Notifier {
    path: PathBuf,
    pub(super) bound: super::Link,
    work: tokio::sync::Mutex<()>,
    state: std::sync::Mutex<State>,
}

#[derive(Default)]
struct State {
    /// What waits now, once runx has said.
    set: Option<Vec<Attention>>,
    holding: bool,
    tested_at: Option<i64>,
    browser_access: Option<Result<Weak<SignIn>, ()>>,
}

impl Notifier {
    pub(crate) fn new(path: PathBuf, bound: &super::Link) -> Arc<Self> {
        Arc::new(Self {
            path,
            bound: bound.clone(),
            work: tokio::sync::Mutex::new(()),
            state: std::sync::Mutex::default(),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn current(&self) -> bool {
        matches!(read::<super::Link>(&self.path.with_file_name("link.json")), Ok(Some(link)) if self.bound.same(&link))
    }

    fn save(&self, kept: &Kept) -> Result<(), String> {
        let _lock = super::lock_link(self.path.parent().ok_or("Missing link directory")?)?;
        if !self.current() {
            return Err("The link has changed.".to_owned());
        }
        write(&self.path, kept)
    }

    fn kept(&self) -> Result<Kept, String> {
        let _guard = super::lock_link(self.path.parent().ok_or("Missing link directory")?)?;
        if !self.current() {
            return Err("The link has changed.".to_owned());
        }
        Ok(read(&self.path)?.unwrap_or_default())
    }

    pub(super) fn bind_browser_access(&self, access: Result<Option<&Arc<SignIn>>, ()>) {
        self.state().browser_access = access.map(|mode| mode.map(Arc::downgrade)).transpose();
    }

    fn reaches(&self, client: &str) -> bool {
        let Some(dir) = self.path.parent() else {
            return false;
        };
        let Ok(guard) = super::lock_link(dir) else {
            return false;
        };
        if !self.current() {
            return false;
        }
        let access = self.state().browser_access.clone();
        match access {
            None => {
                !managed_browser(client)
                    && matches!(read::<Vec<Client>>(&self.path.with_file_name("clients.json")), Ok(Some(clients)) if clients.iter().any(|c| c.id == client))
            }
            Some(Err(())) => false,
            Some(Ok(access)) => {
                drop(guard);
                access
                    .upgrade()
                    .is_some_and(|sign_in| sign_in.admits_push(client))
            }
        }
    }

    /// The push key, made and kept the first time.
    fn key(&self, kept: &mut Kept) -> Result<PushKey, String> {
        if let Some(text) = &kept.key {
            return PushKey::read(text);
        }
        let key = PushKey::generate()?;
        kept.key = Some(key.text());
        self.save(kept)?;
        Ok(key)
    }

    /// What waits now: what was told of what no longer waits is let go, and
    /// anything not yet told starts a hold.
    pub(crate) async fn attention(self: &Arc<Self>, items: Vec<Attention>) -> Result<(), String> {
        let _working = self.work.lock().await;
        self.state().set = Some(items.clone());
        let mut kept = self.kept()?;
        let now = wall_millis();
        let before = kept.told.len();
        kept.told.retain(|notice, told| {
            items.iter().any(|item| &item.notice == notice)
                || told
                    .shown
                    .as_deref()
                    .and_then(millis_of)
                    .is_some_and(|shown| now - shown < SHOWN_KEPT_MILLIS)
        });
        if kept.told.len() != before {
            self.save(&kept)?;
        }
        if items
            .iter()
            .any(|item| !kept.told.contains_key(&item.notice))
        {
            self.hold();
        }
        Ok(())
    }

    /// Hold, then tell, unless a hold already runs.
    fn hold(self: &Arc<Self>) {
        {
            let mut state = self.state();
            if state.holding {
                return;
            }
            state.holding = true;
        }
        let notifier = Arc::clone(self);
        tokio::spawn(async move {
            tokio::time::sleep(HOLD).await;
            notifier.state().holding = false;
            let _ = notifier.tell().await;
        });
    }

    /// Tell each browser what waits that the person chose, wasn't told and
    /// wasn't shown, as one notification.
    async fn tell(self: &Arc<Self>) -> Result<(), String> {
        let _working = self.work.lock().await;
        let Some(items) = self.state().set.clone() else {
            return Ok(());
        };
        let mut kept = self.kept()?;
        let chosen = items
            .iter()
            .filter(|item| match item.kind {
                NoticeKind::Failing => kept.on.failing,
                NoticeKind::Waits | NoticeKind::Proposal => kept.on.waits,
            })
            .collect::<Vec<_>>();
        let due = chosen
            .iter()
            .filter(|item| !kept.told.contains_key(&item.notice))
            .map(|item| item.notice.clone())
            .collect::<Vec<_>>();
        if due.is_empty() {
            return Ok(());
        }
        let at = iso8601_from_unix_millis(wall_millis());
        let payload = json!({"title": "runx", "body": words(&chosen), "tag": "runx-attention", "open": "#today", "at": at});
        let delivered = self.deliver(&mut kept, &payload).await?;
        if delivered.is_empty() {
            return Ok(());
        }
        for notice in due {
            kept.told.entry(notice).or_default().push = Some(at.clone());
        }
        self.save(&kept)
    }

    /// Push `payload` to each browser: one gone is told no more, and how each
    /// went is kept. Which client each went to, and how.
    async fn deliver(
        self: &Arc<Self>,
        kept: &mut Kept,
        payload: &Value,
    ) -> Result<Vec<(String, Pushed)>, String> {
        let key = Arc::new(self.key(kept)?);
        let body = Arc::new(payload.to_string().into_bytes());
        let mut results = Vec::new();
        for browser in kept.browsers.clone() {
            let notifier = Arc::clone(self);
            let (key, body, to) = (Arc::clone(&key), Arc::clone(&body), browser.clone());
            // A push waits on the network, apart from the link's runtime.
            let Some(pushed) = tokio::task::spawn_blocking(move || {
                if !notifier.reaches(&to.client) {
                    return None;
                }
                let now = u64::try_from(wall_millis() / 1_000).unwrap_or_default();
                Some(send(
                    &key,
                    &Subscription {
                        endpoint: &to.endpoint,
                        p256dh: &to.p256dh,
                        auth: &to.auth,
                    },
                    &body,
                    now,
                ))
            })
            .await
            .unwrap_or_else(|error| Some(Pushed::Failed(error.to_string()))) else {
                continue;
            };
            let at = iso8601_from_unix_millis(wall_millis());
            match &pushed {
                Pushed::Gone => kept
                    .browsers
                    .retain(|kept| kept.endpoint != browser.endpoint),
                Pushed::Sent | Pushed::Failed(_) => {
                    if let Some(kept) = kept
                        .browsers
                        .iter_mut()
                        .find(|kept| kept.endpoint == browser.endpoint)
                    {
                        kept.last = Some(Delivery {
                            at,
                            ok: pushed == Pushed::Sent,
                            why: match &pushed {
                                Pushed::Failed(why) => Some(why.clone()),
                                Pushed::Sent | Pushed::Gone => None,
                            },
                        });
                    }
                }
            }
            results.push((browser.client, pushed));
        }
        self.save(kept)?;
        Ok(results)
    }

    pub(super) async fn working(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.work.lock().await
    }

    /// `runx/notify/read`: the push key, the person's choices, and each
    /// browser told, by its client's name.
    pub(crate) async fn view(&self, clients: &[Client]) -> Result<Value, String> {
        let mut kept = self.kept()?;
        let key = self.key(&mut kept)?.public();
        let browsers = kept
            .browsers
            .iter()
            .filter(|browser| self.reaches(&browser.client))
            .map(|browser| {
                let name = clients
                    .iter()
                    .find(|client| client.id == browser.client)
                    .map_or(browser.client.as_str(), |client| client.name.as_str());
                let mut told =
                    json!({"client": browser.client, "name": name, "since": browser.since});
                if let Some(last) = &browser.last {
                    told["last"] = json!(last);
                }
                told
            })
            .collect::<Vec<_>>();
        Ok(json!({"key": key, "on": kept.on, "browsers": browsers}))
    }

    /// `runx/notify/push`: `client`'s browser is told, by the
    /// subscription in `body`.
    pub(crate) async fn subscribe(
        self: &Arc<Self>,
        client: &str,
        body: &Value,
    ) -> Result<Result<(), Refused>, String> {
        let text = |value: &Value| {
            value
                .as_str()
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        let keys = body.get("keys").cloned().unwrap_or(Value::Null);
        let (Some(endpoint), Some(p256dh), Some(auth)) = (
            body.get("endpoint")
                .and_then(text)
                .filter(|endpoint| endpoint.starts_with("https://")),
            keys.get("p256dh").and_then(text),
            keys.get("auth").and_then(text),
        ) else {
            return Ok(Err(refused(
                "notify_subscription_invalid",
                "a subscription is {endpoint, keys: {p256dh, auth}}, its endpoint https",
            )));
        };
        if !is_push_service(&endpoint) {
            return Ok(Err(refused(
                "notify_endpoint_unknown",
                "a subscription's endpoint is a browser's push service",
            )));
        }
        {
            let mut kept = self.kept()?;
            if !self.reaches(client) {
                return Ok(Err(refused(
                    "notify_client_signed_out",
                    "This browser must sign in again.",
                )));
            }
            if kept.browsers.len() >= 2 * BROWSERS_EACH {
                kept.browsers.retain(|browser| {
                    !managed_browser(&browser.client) || self.reaches(&browser.client)
                });
            }
            if kept
                .browsers
                .iter()
                .filter(|browser| self.reaches(&browser.client))
                .count()
                >= BROWSERS_EACH
                && !kept.browsers.iter().any(|browser| browser.client == client)
            {
                return Ok(Err(refused(
                    "notify_subscriptions_full",
                    format!(
                        "a runx's notifications reach at most {BROWSERS_EACH} browsers: turn one off first"
                    ),
                )));
            }
            // One subscription a client, and one client an endpoint.
            kept.browsers
                .retain(|browser| browser.client != client && browser.endpoint != endpoint);
            kept.browsers.push(Browser {
                client: client.to_owned(),
                endpoint,
                p256dh,
                auth,
                since: iso8601_from_unix_millis(wall_millis()),
                last: None,
            });
            self.save(&kept)?;
            // What already waits and wasn't told is told this browser too.
            if self
                .state()
                .set
                .as_ref()
                .is_some_and(|set| set.iter().any(|item| !kept.told.contains_key(&item.notice)))
            {
                self.hold();
            }
        }
        Ok(Ok(()))
    }

    /// `runx/notify/unpush`: `client`'s browser is told no more.
    pub(crate) async fn unsubscribe(&self, client: &str) -> Result<(), String> {
        let mut kept = self.kept()?;
        kept.browsers.retain(|browser| browser.client != client);
        self.save(&kept)
    }

    /// `runx/notify/choices`: what the person is told of, as `body`
    /// changes it.
    pub(crate) async fn choose(&self, body: &Value) -> Result<Result<Value, Refused>, String> {
        let invalid = || {
            refused(
                "notify_choices_invalid",
                "choices are {waits?, failing?}, each true or false",
            )
        };
        let Some(choices) = body.as_object() else {
            return Ok(Err(invalid()));
        };
        let mut chose = (None, None);
        for (name, value) in choices {
            let Some(value) = value.as_bool() else {
                return Ok(Err(invalid()));
            };
            match name.as_str() {
                "waits" => chose.0 = Some(value),
                "failing" => chose.1 = Some(value),
                _ => return Ok(Err(invalid())),
            }
        }
        let mut kept = self.kept()?;
        kept.on.waits = chose.0.unwrap_or(kept.on.waits);
        kept.on.failing = chose.1.unwrap_or(kept.on.failing);
        self.save(&kept)?;
        Ok(Ok(json!({"on": kept.on})))
    }

    /// `runx/notify/shown`: notices the app drew while visible, which
    /// are never told.
    pub(crate) async fn shown(&self, body: &Value) -> Result<Result<(), Refused>, String> {
        let notices = body
            .get("notices")
            .and_then(Value::as_array)
            .filter(|notices| notices.len() <= SHOWN_MOST)
            .and_then(|notices| {
                notices
                    .iter()
                    .map(|notice| notice.as_str().filter(|notice| is_notice(notice)))
                    .collect::<Option<Vec<_>>>()
            });
        let Some(notices) = notices else {
            return Ok(Err(refused(
                "notify_shown_invalid",
                format!("shown is {{notices: [\"sha256:…\"]}}, at most {SHOWN_MOST}"),
            )));
        };
        let mut kept = self.kept()?;
        let at = iso8601_from_unix_millis(wall_millis());
        for notice in notices {
            kept.told
                .entry(notice.to_owned())
                .or_default()
                .shown
                .get_or_insert_with(|| at.clone());
        }
        self.save(&kept)?;
        Ok(Ok(()))
    }

    /// `runx/notify/test`: a test to every browser told, at most every
    /// ten seconds, and how each went.
    pub(crate) async fn test(self: &Arc<Self>) -> Result<Result<Value, Refused>, String> {
        let now = wall_millis();
        if self
            .state()
            .tested_at
            .is_some_and(|tested| now - tested < TEST_EVERY_MILLIS)
        {
            return Ok(Err(refused(
                "notify_test_too_soon",
                "a test was sent a moment ago: wait a few seconds",
            )));
        }
        let mut kept = self.kept()?;
        if kept.browsers.is_empty() {
            return Ok(Err(refused(
                "notify_nowhere",
                "no browser of this runx takes notifications: turn them on first",
            )));
        }
        self.state().tested_at = Some(now);
        let payload = json!({"title": "runx", "body": "This is a test", "tag": "runx-test", "open": "#settings", "at": iso8601_from_unix_millis(now)});
        let results = self.deliver(&mut kept, &payload).await?;
        let failed = results
            .iter()
            .filter_map(|(client, pushed)| match pushed {
                Pushed::Failed(why) => Some(json!({"client": client, "why": why})),
                Pushed::Sent | Pushed::Gone => None,
            })
            .collect::<Vec<_>>();
        let count = |wanted: &Pushed| {
            results
                .iter()
                .filter(|(_, pushed)| pushed == wanted)
                .count()
        };
        Ok(Ok(
            json!({"sent": count(&Pushed::Sent), "failed": failed, "gone": count(&Pushed::Gone)}),
        ))
    }
}

/// Whether `text` is a notice's id.
fn is_notice(text: &str) -> bool {
    text.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// The notification's words: what waits and what's failing, counted, and
/// nothing that names them.
fn words(items: &[&Attention]) -> String {
    let failing = items
        .iter()
        .filter(|item| item.kind == NoticeKind::Failing)
        .count();
    let waits = items.len() - failing;
    let parts = [
        match waits {
            0 => None,
            1 => Some("1 thing waits on you".to_owned()),
            n => Some(format!("{n} things wait on you")),
        },
        match failing {
            0 => None,
            1 => Some("a loop is failing".to_owned()),
            n => Some(format!("{n} loops are failing")),
        },
    ];
    parts
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" and ")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn fixture(dir: &std::path::Path) -> Arc<Notifier> {
        let link =
            serde_json::from_value(json!({"home":"fixture","serve":"127.0.0.1:47950"})).unwrap();
        write(&dir.join("link.json"), &link).unwrap();
        Notifier::new(dir.join("link-notify.json"), &link)
    }

    #[test]
    fn a_late_delivery_cannot_restore_a_retired_link() {
        let root = tempfile::tempdir().unwrap();
        let notifier = fixture(root.path());
        let kept = notifier.kept().unwrap();
        std::fs::remove_file(root.path().join("link.json")).unwrap();
        assert!(notifier.kept().is_err());
        assert!(notifier.save(&kept).is_err());
        assert!(!notifier.path.exists());
        assert!(!notifier.reaches("paired"));
    }

    fn attention(notice: char, kind: NoticeKind) -> Attention {
        Attention {
            notice: format!("sha256:{}", notice.to_string().repeat(64)),
            kind,
        }
    }

    #[test]
    fn a_notification_counts_what_waits_and_fails_and_names_none_of_it() {
        let (a, b, c) = (
            attention('a', NoticeKind::Waits),
            attention('b', NoticeKind::Proposal),
            attention('c', NoticeKind::Failing),
        );
        assert_eq!(words(&[&a]), "1 thing waits on you");
        assert_eq!(
            words(&[&a, &b, &c]),
            "2 things wait on you and a loop is failing"
        );
        assert_eq!(words(&[&c, &c]), "2 loops are failing");
    }

    /// What was told is let go once its notice no longer waits, but one the
    /// app showed is kept a day, as the app may show it first.
    #[tokio::test]
    async fn what_was_told_is_kept_while_it_waits_and_what_was_shown_a_day() {
        let root = tempfile::tempdir().unwrap();
        let notifier = fixture(root.path());
        let (a, b) = (
            attention('a', NoticeKind::Waits),
            attention('b', NoticeKind::Waits),
        );
        notifier
            .shown(&json!({"notices": [a.notice, b.notice]}))
            .await
            .unwrap()
            .unwrap();
        let mut kept = notifier.kept().unwrap();
        kept.told.get_mut(&a.notice).unwrap().shown = Some(iso8601_from_unix_millis(
            wall_millis() - SHOWN_KEPT_MILLIS - 1,
        ));
        write(&notifier.path, &kept).unwrap();
        notifier.attention(Vec::new()).await.unwrap();
        let told = notifier.kept().unwrap().told;
        assert!(!told.contains_key(&a.notice));
        assert!(told.contains_key(&b.notice));
    }

    #[tokio::test]
    async fn a_subscription_is_a_push_services_and_one_a_client() {
        let root = tempfile::tempdir().unwrap();
        let notifier = fixture(root.path());
        let clients = root.path().join("clients.json");
        write(&clients, &json!([{"id":"client_a","name":"browser","key":"test","person":"owner","linked_at":"now"}])).unwrap();
        let subscription =
            |endpoint: &str| json!({"endpoint": endpoint, "keys": {"p256dh": "k", "auth": "a"}});
        let refused = notifier
            .subscribe("client_a", &subscription("https://evil.example/push"))
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(refused.code, "notify_endpoint_unknown");
        for endpoint in [
            "https://fcm.googleapis.com/fcm/send/1",
            "https://fcm.googleapis.com/fcm/send/2",
        ] {
            notifier
                .subscribe("client_a", &subscription(endpoint))
                .await
                .unwrap()
                .unwrap();
        }
        let browsers = notifier.kept().unwrap().browsers;
        assert_eq!(browsers.len(), 1);
        assert_eq!(
            browsers[0].endpoint,
            "https://fcm.googleapis.com/fcm/send/2"
        );
        assert!(notifier.reaches("client_a"));
        std::fs::remove_file(clients).unwrap();
        assert!(!notifier.reaches("client_a"));
        // Its key is made once and kept.
        let view = notifier.view(&[]).await.unwrap();
        assert_eq!(view["key"], notifier.view(&[]).await.unwrap()["key"]);
        assert_eq!(view["on"], json!({"waits": true, "failing": true}));
    }

    #[tokio::test]
    async fn choices_take_only_waits_and_failing() {
        let root = tempfile::tempdir().unwrap();
        let notifier = fixture(root.path());
        let chose = notifier
            .choose(&json!({"failing": false}))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(chose, json!({"on": {"waits": true, "failing": false}}));
        for wrong in [json!({"other": true}), json!({"waits": "yes"}), json!([])] {
            assert_eq!(
                notifier.choose(&wrong).await.unwrap().unwrap_err().code,
                "notify_choices_invalid"
            );
        }
    }
}
