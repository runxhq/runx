use serde::{Deserialize, Serialize};

use super::HostedApiOperationError;
use super::request::{non_empty, send_json};
use crate::http::{HttpMethod, RuntimeHttpTransport};

/// A sign-in runx.ai started for this terminal (RFC 8628): the code runx polls
/// with, and the code and page the person confirms it on while signed in to
/// runx.ai.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct HostedDeviceSignIn {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// Where a device sign-in stands when runx polls it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostedDevicePoll {
    /// The person allowed it: the key, which runx.ai hands over once.
    SignedIn(HostedProviderTokenLoginResponse),
    /// The person hasn't confirmed the code yet.
    Pending,
    /// runx polled sooner than it was told to: it waits longer from now on.
    SlowDown,
    /// The person denied it on runx.ai.
    Denied,
    /// Its time passed, or its key was already taken.
    Expired,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct HostedProviderTokenLoginResponse {
    pub status: String,
    pub principal_id: String,
    pub credential_id: String,
    pub token: String,
}

#[derive(Serialize)]
struct LoginStartRequest<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    purpose: Option<&'a str>,
}

#[derive(Serialize)]
struct DeviceStartRequest<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    purpose: Option<&'a str>,
}

#[derive(Serialize)]
struct DevicePollRequest<'a> {
    device_code: &'a str,
}

pub fn start_hosted_device_sign_in(
    transport: &impl RuntimeHttpTransport,
    base_url: &str,
    purpose: Option<&str>,
) -> Result<HostedDeviceSignIn, HostedApiOperationError> {
    let body = serde_json::to_string(&DeviceStartRequest {
        purpose: non_empty(purpose),
    })
    .map_err(|error| invalid_request("device sign-in request", error))?;
    let started: HostedDeviceSignIn = send_json(
        transport,
        base_url,
        "device sign-in",
        HttpMethod::Post,
        "/v1/login/device",
        None,
        Some(body),
    )?;
    // The person confirms the code on a page: a start without both, or with a
    // page that isn't a web page, can't be confirmed, so nothing is polled.
    let page = |value: &str| {
        url::Url::parse(value).is_ok_and(|url| matches!(url.scheme(), "https" | "http"))
    };
    if started.device_code.trim().is_empty()
        || started.user_code.trim().is_empty()
        || !page(&started.verification_uri)
        || !page(&started.verification_uri_complete)
    {
        return Err(HostedApiOperationError::InvalidJson {
            operation: "device sign-in",
            message: "runx.ai named no code, or no page to confirm it on".to_owned(),
        });
    }
    Ok(started)
}

/// One poll of a device sign-in. runx.ai answers a sign-in still waiting, or
/// ended, as an error with its RFC 8628 code; each is a state here, and any
/// other refusal stays an error.
pub fn poll_hosted_device_sign_in(
    transport: &impl RuntimeHttpTransport,
    base_url: &str,
    device_code: &str,
) -> Result<HostedDevicePoll, HostedApiOperationError> {
    let body = serde_json::to_string(&DevicePollRequest { device_code })
        .map_err(|error| invalid_request("device sign-in poll", error))?;
    let error = match send_json(
        transport,
        base_url,
        "device sign-in poll",
        HttpMethod::Post,
        "/v1/login/device/token",
        None,
        Some(body),
    ) {
        Ok(signed) => return Ok(HostedDevicePoll::SignedIn(signed)),
        Err(error) => error,
    };
    let state = match &error {
        HostedApiOperationError::Api {
            status: 400, code, ..
        } => match code.as_str() {
            "authorization_pending" => Some(HostedDevicePoll::Pending),
            "slow_down" => Some(HostedDevicePoll::SlowDown),
            "access_denied" => Some(HostedDevicePoll::Denied),
            "expired_token" => Some(HostedDevicePoll::Expired),
            _ => None,
        },
        _ => None,
    };
    state.ok_or(error)
}

pub fn exchange_hosted_provider_token(
    transport: &impl RuntimeHttpTransport,
    base_url: &str,
    provider: &str,
    purpose: Option<&str>,
    provider_token: &str,
) -> Result<HostedProviderTokenLoginResponse, HostedApiOperationError> {
    let body = serde_json::to_string(&LoginStartRequest {
        provider: Some(provider),
        purpose: non_empty(purpose),
    })
    .map_err(|error| invalid_request("provider-token login request", error))?;
    send_json(
        transport,
        base_url,
        "provider-token login",
        HttpMethod::Post,
        "/v1/login/provider-token",
        Some(provider_token),
        Some(body),
    )
}

fn invalid_request(operation: &'static str, error: serde_json::Error) -> HostedApiOperationError {
    HostedApiOperationError::InvalidRequest {
        operation,
        message: error.to_string(),
    }
}
