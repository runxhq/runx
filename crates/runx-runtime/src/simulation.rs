//! A simulation's providers keep a clock of their own. When sim mode stands
//! runx at a time, it tells them, and they answer when they next need runx.

use std::time::Duration;

use serde::Deserialize;

use crate::http::{
    ExactLoopbackHttpTransport, HttpMethod, ReqwestHttpTransport, RuntimeHttpHeader,
    RuntimeHttpRequest, RuntimeHttpTransport,
};
use crate::{HOSTED_API_TOKEN_ENV, WorkspaceEnv};

/// The workspace variable naming a simulation's providers: a local HTTP
/// service's origin.
pub const SIM_PROVIDER_ENV: &str = "RUNX_SIM_PROVIDER";

/// The providers of a simulation, at the local service `RUNX_SIM_PROVIDER`
/// names, reached with the workspace's public API token.
pub struct SimulationProvider {
    transport: ExactLoopbackHttpTransport,
    endpoint: String,
    token: RuntimeHttpHeader,
}

impl SimulationProvider {
    /// The workspace's simulation providers, when it names them.
    pub fn configured(workspace: &WorkspaceEnv) -> Result<Option<Self>, String> {
        let Some(base) = workspace.env().get(SIM_PROVIDER_ENV) else {
            return Ok(None);
        };
        let url = url::Url::parse(base).map_err(|_| format!("invalid {SIM_PROVIDER_ENV}"))?;
        if url.scheme() != "http"
            || url.host_str() != Some("127.0.0.1")
            || url.path() != "/"
            || url.port().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(format!(
                "{SIM_PROVIDER_ENV} must be a local HTTP service origin"
            ));
        }
        let token = workspace
            .env()
            .get(HOSTED_API_TOKEN_ENV)
            .filter(|token| !token.is_empty())
            .ok_or_else(|| format!("{SIM_PROVIDER_ENV} needs {HOSTED_API_TOKEN_ENV}"))?;
        let endpoint = format!("{}/simulation/settle", base.trim_end_matches('/'));
        let transport = ReqwestHttpTransport::for_exact_loopback_post(&endpoint)
            .map_err(|error| error.to_string())?
            .with_request_timeout(Some(Duration::from_secs(2)));
        Ok(Some(Self {
            transport,
            endpoint,
            token: RuntimeHttpHeader::new("authorization", format!("Bearer {token}")),
        }))
    }

    /// Tell the providers runx stands at `at`, in milliseconds since the
    /// epoch, and read when they next fall due: a later time, or none.
    pub fn settle(&self, at: i64) -> Result<Option<i64>, String> {
        #[derive(Deserialize)]
        struct Deadlines {
            next_due: Option<i64>,
        }
        let response = self
            .transport
            .send_limited(
                RuntimeHttpRequest {
                    method: HttpMethod::Post,
                    url: self.endpoint.clone(),
                    headers: vec![
                        self.token.clone(),
                        RuntimeHttpHeader::new("content-type", "application/json"),
                    ],
                    body: Some(serde_json::json!({ "at": at }).to_string().into()),
                },
                1024,
            )
            .map_err(|error| format!("reaching simulation provider: {error}"))?;
        if response.status != 200 {
            return Err(format!(
                "simulation provider refused time (HTTP {})",
                response.status
            ));
        }
        let deadlines: Deadlines = serde_json::from_str(&response.body)
            .map_err(|error| format!("invalid simulation deadlines: {error}"))?;
        match deadlines.next_due {
            Some(due) if due <= at => {
                Err("simulation provider returned a non-future deadline".to_owned())
            }
            due => Ok(due),
        }
    }
}
