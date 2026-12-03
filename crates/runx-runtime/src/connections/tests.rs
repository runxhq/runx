use std::collections::VecDeque;
use std::sync::Mutex;

use serde_json::json;

use super::{
    Account, ConnectKey, ConnectionFault, Facts, Issuer, Made, Need, Tokens, access_token,
    connect_signature_words, keep, read,
};
use crate::http::{
    RuntimeHttpError, RuntimeHttpRequest, RuntimeHttpResponse, RuntimeHttpTransport,
};
use crate::paths::RunxPaths;

/// A provider, or runx.ai, that answers each request with the next answer
/// it was given, and keeps what it was sent.
#[derive(Default)]
struct Answers {
    next: Mutex<VecDeque<Result<RuntimeHttpResponse, RuntimeHttpError>>>,
    sent: Mutex<Vec<RuntimeHttpRequest>>,
}

impl Answers {
    fn of(answers: Vec<Result<RuntimeHttpResponse, RuntimeHttpError>>) -> Self {
        Self {
            next: Mutex::new(answers.into()),
            sent: Mutex::default(),
        }
    }
    fn sent(&self) -> Vec<RuntimeHttpRequest> {
        self.sent
            .lock()
            .map(|sent| sent.clone())
            .unwrap_or_default()
    }
}

impl RuntimeHttpTransport for Answers {
    fn send(&self, request: RuntimeHttpRequest) -> Result<RuntimeHttpResponse, RuntimeHttpError> {
        if let Ok(mut sent) = self.sent.lock() {
            sent.push(request);
        }
        self.next
            .lock()
            .ok()
            .and_then(|mut next| next.pop_front())
            .unwrap_or_else(|| Ok(RuntimeHttpResponse::new(500, "no answer left")))
    }
}

fn ok(body: serde_json::Value) -> Result<RuntimeHttpResponse, RuntimeHttpError> {
    Ok(RuntimeHttpResponse::new(200, body.to_string()))
}

fn home() -> Result<(tempfile::TempDir, RunxPaths), String> {
    let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let env = std::collections::BTreeMap::from([(
        "RUNX_HOME".to_owned(),
        dir.path().display().to_string(),
    )]);
    let paths = RunxPaths::resolve(&env, dir.path());
    Ok((dir, paths))
}

/// A connection made now whose access token lasts `lasts` seconds.
fn made(paths: &RunxPaths, issuer: Issuer, lasts: i64) -> Result<(), String> {
    keep(
        paths,
        Made {
            id: "connection_1".to_owned(),
            connector: "google/gmail".to_owned(),
            account: Account {
                id: "sub-1".to_owned(),
                login: "sub-1".to_owned(),
            },
            scopes: vec!["mail.read".to_owned()],
            issuer,
            facts: Facts::default(),
            tokens: Tokens::from_answer(json!({
                "access_token": "a1", "refresh_token": "r1", "expires_in": lasts,
            }))?,
            made_at: "2026-12-01T00:00:00Z".to_owned(),
        },
    )
    .map(drop)
    .map_err(|fault| fault.to_string())
}

fn direct() -> Issuer {
    Issuer::Direct {
        token_url: "https://provider.example/token".to_owned(),
        client_id: "app".to_owned(),
        client_secret: None,
    }
}

fn no_key() -> Result<ConnectKey, String> {
    Err("no key in this test".to_owned())
}

fn token(paths: &RunxPaths, need: Need, provider: &Answers) -> Result<String, ConnectionFault> {
    access_token(paths, "connection_1", need, provider, &no_key)
        .map(|token| token.expose().to_owned())
}

/// A token with time left is given as it is, and nothing is sent.
#[test]
fn a_token_with_time_left_is_given_without_a_refresh() -> Result<(), String> {
    let (_dir, paths) = home()?;
    made(&paths, direct(), 3_600)?;
    let provider = Answers::default();
    assert_eq!(
        token(&paths, Need::Fresh, &provider).map_err(|f| f.to_string())?,
        "a1"
    );
    assert!(provider.sent().is_empty());
    Ok(())
}

/// A token about to end is refreshed, and the rotated refresh token is the
/// one kept: the next refresh sends it.
#[test]
fn a_token_about_to_end_is_refreshed_and_the_rotated_token_kept() -> Result<(), String> {
    let (_dir, paths) = home()?;
    made(&paths, direct(), 30)?;
    let provider = Answers::of(vec![
        ok(json!({"access_token": "a2", "refresh_token": "r2", "expires_in": 30})),
        ok(json!({"access_token": "a3", "expires_in": 3_600})),
    ]);
    assert_eq!(
        token(&paths, Need::Fresh, &provider).map_err(|f| f.to_string())?,
        "a2"
    );
    assert_eq!(
        token(&paths, Need::Fresh, &provider).map_err(|f| f.to_string())?,
        "a3"
    );
    let sent = provider.sent();
    assert!(
        sent[0]
            .body_text()
            .is_some_and(|body| body.contains("refresh_token=r1"))
    );
    assert!(
        sent[1]
            .body_text()
            .is_some_and(|body| body.contains("refresh_token=r2"))
    );
    // A refresh that gave no refresh token kept r2.
    let connection = read(&paths, "connection_1")
        .map_err(|f| f.to_string())?
        .ok_or("kept")?;
    let tokens = super::tokens(&paths, &connection).map_err(|f| f.to_string())?;
    assert_eq!(tokens.refresh_token(), Some("r2"));
    Ok(())
}

/// A provider that refused the token is asked for a new one, whatever the
/// expiry says.
#[test]
fn a_refused_token_is_renewed_whatever_its_expiry_says() -> Result<(), String> {
    let (_dir, paths) = home()?;
    made(&paths, direct(), 3_600)?;
    let provider = Answers::of(vec![ok(json!({"access_token": "a2"}))]);
    assert_eq!(
        token(&paths, Need::Renewed, &provider).map_err(|f| f.to_string())?,
        "a2"
    );
    assert_eq!(provider.sent().len(), 1);
    Ok(())
}

/// `invalid_grant` ends the connection with the provider's words, and it's
/// never refreshed again.
#[test]
fn invalid_grant_ends_the_connection_for_good() -> Result<(), String> {
    let (_dir, paths) = home()?;
    made(&paths, direct(), 0)?;
    let provider = Answers::of(vec![Ok(RuntimeHttpResponse::new(
        400,
        json!({"error": "invalid_grant", "error_description": "Token has been expired or revoked."})
            .to_string(),
    ))]);
    for _ in 0..2 {
        match token(&paths, Need::Fresh, &provider) {
            Err(ConnectionFault::Ended { why, .. }) => {
                assert_eq!(why, "invalid_grant: Token has been expired or revoked.");
            }
            other => return Err(format!("{other:?}")),
        }
    }
    assert_eq!(provider.sent().len(), 1);
    Ok(())
}

/// A failure for now leaves the connection as it was: the next use tries
/// again with the same refresh token.
#[test]
fn a_failure_for_now_leaves_the_connection_as_it_was() -> Result<(), String> {
    let (_dir, paths) = home()?;
    made(&paths, direct(), 0)?;
    let provider = Answers::of(vec![
        Ok(RuntimeHttpResponse::new(503, "down")),
        ok(json!({"access_token": "a2"})),
    ]);
    assert!(matches!(
        token(&paths, Need::Fresh, &provider),
        Err(ConnectionFault::Transient { .. })
    ));
    assert_eq!(
        token(&paths, Need::Fresh, &provider).map_err(|f| f.to_string())?,
        "a2"
    );
    let sent = provider.sent();
    assert!(sent.iter().all(|request| {
        request
            .body_text()
            .is_some_and(|body| body.contains("refresh_token=r1"))
    }));
    Ok(())
}

/// Through runx.ai, a refresh carries the ticket and is signed by the home's
/// key; runx.ai's `connection_ended` ends the connection.
#[test]
fn a_refresh_through_runx_ai_is_signed_and_its_end_is_the_connections() -> Result<(), String> {
    let (_dir, paths) = home()?;
    let issuer = Issuer::RunxAi {
        api: "https://api.runx.example".to_owned(),
        app: "google".to_owned(),
        ticket: "ticket-1".to_owned(),
    };
    made(&paths, issuer, 0)?;
    let runx_ai = Answers::of(vec![
        ok(json!({"tokens": {"access_token": "a2", "expires_in": 0}})),
        Ok(RuntimeHttpResponse::new(
            400,
            json!({"code": "connection_ended", "why": "the person revoked runx's access"})
                .to_string(),
        )),
    ]);
    let key = || ConnectKey::of(&paths);
    let first = access_token(&paths, "connection_1", Need::Fresh, &runx_ai, &key)
        .map_err(|fault| fault.to_string())?;
    assert_eq!(first.expose(), "a2");
    let sent = runx_ai.sent();
    let request = &sent[0];
    assert_eq!(
        request.url,
        "https://api.runx.example/v1/connections/refresh"
    );
    let header = |name: &str| {
        request
            .headers
            .iter()
            .find(|header| header.name == name)
            .map(|header| header.value.clone())
            .unwrap_or_default()
    };
    let body = request.body_text().unwrap_or_default();
    assert!(body.contains("\"ticket\":\"ticket-1\"") && body.contains("\"refresh_token\":\"r1\""));
    let words = connect_signature_words(
        &header("runx-time"),
        "POST",
        "/v1/connections/refresh",
        body.as_bytes(),
    );
    use base64::Engine as _;
    let decode = |text: String| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(text);
    let (public, signature) = (
        decode(header("runx-key")).map_err(|error| error.to_string())?,
        decode(header("runx-signature")).map_err(|error| error.to_string())?,
    );
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, public)
        .verify(words.as_bytes(), &signature)
        .map_err(|_| "the signature isn't the home's".to_owned())?;
    match access_token(&paths, "connection_1", Need::Fresh, &runx_ai, &key) {
        Err(ConnectionFault::Ended { why, .. }) => {
            assert_eq!(why, "the person revoked runx's access")
        }
        other => return Err(format!("{other:?}")),
    }
    Ok(())
}

/// Revoking a connection whose provider keeps one grant per account for the
/// app ends the account's other connections through that app, and no one
/// else's.
#[test]
fn a_revoke_ends_the_connections_that_share_its_grant() -> Result<(), String> {
    let (_dir, paths) = home()?;
    let connection = |id: &str, connector: &str, account: &str, tokens| Made {
        id: id.to_owned(),
        connector: connector.to_owned(),
        account: Account {
            id: account.to_owned(),
            login: account.to_owned(),
        },
        scopes: Vec::new(),
        issuer: Issuer::RunxAi {
            api: "https://api.runx.example".to_owned(),
            app: "google".to_owned(),
            ticket: format!("ticket-{id}"),
        },
        facts: Facts {
            combined_grant: Some(true),
            ..Facts::default()
        },
        tokens,
        made_at: "2026-12-03T00:00:00Z".to_owned(),
    };
    for (id, connector, account) in [
        ("connection_mail", "google/gmail", "sub-1"),
        ("connection_calendar", "google/calendar", "sub-1"),
        ("connection_theirs", "google/calendar", "sub-2"),
    ] {
        let tokens = Tokens::from_answer(json!({"access_token": "a", "refresh_token": "r"}))?;
        keep(&paths, connection(id, connector, account, tokens)).map_err(|f| f.to_string())?;
    }
    let runx_ai = Answers::of(vec![Ok(RuntimeHttpResponse::new(204, ""))]);
    let revocation = super::revoke(&paths, "connection_mail", &runx_ai, &|| {
        ConnectKey::of(&paths)
    })
    .map_err(|f| f.to_string())?;
    assert_eq!(revocation.untold, None);
    assert_eq!(
        revocation
            .ended
            .iter()
            .map(|ended| ended.id.as_str())
            .collect::<Vec<_>>(),
        ["connection_calendar"]
    );
    assert!(
        read(&paths, "connection_mail")
            .map_err(|f| f.to_string())?
            .is_none()
    );
    match access_token(
        &paths,
        "connection_calendar",
        Need::Fresh,
        &runx_ai,
        &no_key,
    ) {
        Err(ConnectionFault::Ended { why, .. }) => assert_eq!(
            why,
            "its grant was revoked with google/gmail's connection connection_mail"
        ),
        other => return Err(format!("{other:?}")),
    }
    let theirs = read(&paths, "connection_theirs")
        .map_err(|f| f.to_string())?
        .ok_or("theirs is kept")?;
    assert!(theirs.ended.is_none());
    assert_eq!(runx_ai.sent().len(), 1);
    Ok(())
}

/// Two processes asking at once send one refresh: the second waits on the
/// lock and reads the token the first wrote.
#[test]
fn two_asking_at_once_send_one_refresh() -> Result<(), String> {
    let (_dir, paths) = home()?;
    made(&paths, direct(), 0)?;
    let provider = Answers::of(vec![ok(json!({"access_token": "a2", "expires_in": 3_600}))]);
    let tokens = std::thread::scope(|scope| {
        let asks = (0..2)
            .map(|_| scope.spawn(|| token(&paths, Need::Fresh, &provider)))
            .collect::<Vec<_>>();
        asks.into_iter()
            .map(|ask| {
                ask.join()
                    .map_err(|_| "a thread".to_owned())?
                    .map_err(|f| f.to_string())
            })
            .collect::<Result<Vec<_>, String>>()
    })?;
    assert_eq!(tokens, vec!["a2".to_owned(), "a2".to_owned()]);
    assert_eq!(provider.sent().len(), 1);
    Ok(())
}

/// A connection whose refresh token idles out is kept alive halfway through
/// what's left of its window; one with a fixed lifetime, or one its provider
/// ended, isn't.
#[test]
fn only_an_idle_window_is_kept_alive_halfway_through_what_is_left() -> Result<(), String> {
    use super::{Connection, Ended, Lifetime, LifetimeKind, keep_alive_due};
    let (_dir, paths) = home()?;
    made(&paths, direct(), 3_600)?;
    let kept = read(&paths, "connection_1")
        .map_err(|f| f.to_string())?
        .ok_or("kept")?;
    let refreshed = crate::time::millis_of(&kept.refreshed_at).ok_or("a time")?;
    let with = |kind, ended: Option<Ended>| Connection {
        facts: Facts {
            refresh_lifetime: Some(Lifetime { kind, seconds: 100 }),
            ..Facts::default()
        },
        ended,
        ..kept.clone()
    };
    let due = keep_alive_due(&[with(LifetimeKind::Idle, None)], refreshed);
    assert_eq!(due.get("connection_1"), Some(&(refreshed + 50_000)));
    assert!(keep_alive_due(&[with(LifetimeKind::Fixed, None)], refreshed).is_empty());
    let ended = Ended {
        at: kept.refreshed_at.clone(),
        why: "revoked".to_owned(),
    };
    assert!(keep_alive_due(&[with(LifetimeKind::Idle, Some(ended))], refreshed).is_empty());
    Ok(())
}
