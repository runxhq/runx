use super::*;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use runx_runtime::{RuntimeHttpRequest, RuntimeHttpResponse};

const LIFETIME: Duration = Duration::from_secs(600);

struct PollFixture {
    now: Cell<Instant>,
    requests: RefCell<Vec<RuntimeHttpRequest>>,
    responses: RefCell<VecDeque<RuntimeHttpResponse>>,
    sleeps: RefCell<Vec<Duration>>,
}

impl PollFixture {
    fn new(responses: Vec<RuntimeHttpResponse>) -> Self {
        Self {
            now: Cell::new(Instant::now()),
            requests: RefCell::new(Vec::new()),
            responses: RefCell::new(responses.into()),
            sleeps: RefCell::new(Vec::new()),
        }
    }

    fn run(
        &self,
        interval: u64,
        deadline: Instant,
    ) -> Result<HostedProviderTokenLoginResponse, LoginCliError> {
        wait_for_device_sign_in(
            self,
            "https://runx.test",
            &HostedDeviceSignIn {
                device_code: "rxd_fixture".to_owned(),
                user_code: "BCDF-GHJK".to_owned(),
                verification_uri: "https://connect.runx.test/device".to_owned(),
                verification_uri_complete: "https://connect.runx.test/device?user_code=BCDF-GHJK"
                    .to_owned(),
                expires_in: LIFETIME.as_secs(),
                interval,
            },
            &|duration| {
                self.sleeps.borrow_mut().push(duration);
                self.now.set(self.now.get() + duration);
            },
            &|| self.now.get(),
            deadline,
        )
    }
}

impl Transport for PollFixture {
    fn send(&self, request: RuntimeHttpRequest) -> Result<RuntimeHttpResponse, RuntimeHttpError> {
        self.requests.borrow_mut().push(request);
        Ok(self.responses.borrow_mut().pop_front().unwrap_or_else(|| {
            RuntimeHttpResponse::new(500, "missing device sign-in fixture response")
        }))
    }
}

/// runx.ai's answer to a poll that is not the key: its RFC 8628 code.
fn answered(code: &str) -> RuntimeHttpResponse {
    RuntimeHttpResponse::new(
        400,
        serde_json::json!({ "code": code, "error": "fixture" }).to_string(),
    )
}

fn allowed() -> RuntimeHttpResponse {
    RuntimeHttpResponse::new(
        200,
        serde_json::json!({
            "status": "success",
            "principal_id": "user_fixture",
            "credential_id": "cred_fixture",
            "token": "rxk_fixture_login"
        })
        .to_string(),
    )
}

#[test]
fn each_poll_waits_the_interval_first_and_the_key_is_taken_once_allowed()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = PollFixture::new(vec![answered("authorization_pending"), allowed()]);
    let signed = fixture.run(5, fixture.now.get() + LIFETIME)?;
    assert_eq!(signed.token, "rxk_fixture_login");
    assert_eq!(*fixture.sleeps.borrow(), vec![Duration::from_secs(5); 2]);
    let requests = fixture.requests.borrow();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url, "https://runx.test/v1/login/device/token");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(requests[0].body_text().unwrap_or_default())?,
        serde_json::json!({ "device_code": "rxd_fixture" })
    );
    Ok(())
}

#[test]
fn told_to_slow_down_every_later_poll_waits_five_seconds_longer()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = PollFixture::new(vec![
        answered("slow_down"),
        answered("authorization_pending"),
        answered("slow_down"),
        allowed(),
    ]);
    fixture.run(5, fixture.now.get() + LIFETIME)?;
    assert_eq!(
        *fixture.sleeps.borrow(),
        [5, 10, 10, 15].map(Duration::from_secs).to_vec()
    );
    Ok(())
}

#[test]
fn a_denied_or_ended_sign_in_stops_at_once() {
    for (code, denied) in [("access_denied", true), ("expired_token", false)] {
        let fixture = PollFixture::new(vec![answered(code), allowed()]);
        let result = fixture.run(5, fixture.now.get() + LIFETIME);
        assert!(match result {
            Err(LoginCliError::SignInDenied) => denied,
            Err(LoginCliError::SignInExpired) => !denied,
            _ => false,
        });
        assert_eq!(fixture.requests.borrow().len(), 1);
    }
}

#[test]
fn no_poll_starts_at_or_past_the_sign_ins_end() {
    let fixture = PollFixture::new(vec![answered("authorization_pending"); 4]);
    let deadline = fixture.now.get() + Duration::from_secs(12);
    let result = fixture.run(5, deadline);
    assert!(matches!(result, Err(LoginCliError::SignInExpired)));
    // Two full waits and polls, then a last wait cut to what remains, and no poll after it.
    assert_eq!(fixture.requests.borrow().len(), 2);
    assert_eq!(
        *fixture.sleeps.borrow(),
        [5, 5, 2].map(Duration::from_secs).to_vec()
    );
    assert_eq!(fixture.now.get(), deadline);
}

#[test]
fn a_sign_in_already_ended_starts_no_request() {
    let fixture = PollFixture::new(vec![allowed()]);
    let result = fixture.run(5, fixture.now.get());
    assert!(matches!(result, Err(LoginCliError::SignInExpired)));
    assert!(fixture.requests.borrow().is_empty());
    assert!(fixture.sleeps.borrow().is_empty());
}

#[test]
fn any_other_refusal_stays_an_error_and_is_not_retried() {
    let fixture = PollFixture::new(vec![answered("rate_limited")]);
    let result = fixture.run(5, fixture.now.get() + LIFETIME);
    assert!(matches!(result, Err(LoginCliError::Http(_))));
    assert_eq!(fixture.requests.borrow().len(), 1);
}
