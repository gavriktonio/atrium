use std::time::Duration;

use lifehub_core::api::{
    AcceptRequest, AcceptResponse, ApiError, CaptureRequest, CaptureResponse, FormOptions,
    LlmInput, LlmInputRequest,
};
use lifehub_core::capture::CapturePayload;
use lifehub_core::model::TaskDraft;
use lifehub_core::suggestion::Suggestion;
use reqwest::{Method, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The hub could not be reached (offline, tailnet down, timeout).
    #[error("the hub is unreachable: {0}")]
    Unreachable(String),
    /// The hub answered with an error.
    #[error("the hub refused ({status}): {message}")]
    Api { status: u16, message: String },
}

impl ClientError {
    pub fn is_unreachable(&self) -> bool {
        matches!(self, Self::Unreachable(_))
    }

    /// The request itself is wrong (4xx); retrying it will not help.
    pub fn is_rejected(&self) -> bool {
        matches!(self, Self::Api { status, .. } if (400..500).contains(status))
    }
}

pub type Result<T, E = ClientError> = std::result::Result<T, E>;

#[derive(Clone)]
pub struct HubClient {
    base: String,
    token: String,
    http: reqwest::Client,
}

impl HubClient {
    /// `base` is e.g. `http://hermes-live:7410`. `timeout` covers one
    /// request; a capture waits for the AI's guesses, so keep it generous.
    pub fn new(base: &str, token: &str, timeout: Duration) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(timeout)
            .user_agent(concat!("lifehub-edge/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("reqwest client");
        Self {
            base: base.trim_end_matches('/').to_owned(),
            token: token.to_owned(),
            http,
        }
    }

    async fn call<B: Serialize, T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<T> {
        let mut req = self
            .http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(&self.token);
        if let Some(b) = body {
            req = req.json(b);
        }
        let res = req
            .send()
            .await
            .map_err(|e| ClientError::Unreachable(e.to_string()))?;
        let status = res.status();
        if status.is_success() {
            return res
                .json()
                .await
                .map_err(|e| ClientError::Unreachable(format!("bad response: {e}")));
        }
        // A proxy or a restarting hub answers 502/503: treat as unreachable.
        if matches!(
            status,
            StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT
        ) {
            return Err(ClientError::Unreachable(format!("hub answered {status}")));
        }
        let message = res
            .json::<ApiError>()
            .await
            .map(|e| e.error)
            .unwrap_or_else(|_| status.to_string());
        Err(ClientError::Api {
            status: status.as_u16(),
            message,
        })
    }

    pub async fn health(&self) -> Result<()> {
        self.call::<(), serde_json::Value>(Method::GET, "/health", None)
            .await
            .map(|_| ())
    }

    pub async fn form_options(&self) -> Result<FormOptions> {
        self.call::<(), _>(Method::GET, "/v1/form-options", None)
            .await
    }

    pub async fn capture(
        &self,
        client_id: Uuid,
        capture: &CapturePayload,
    ) -> Result<CaptureResponse> {
        let body = CaptureRequest {
            client_id,
            capture: capture.clone(),
        };
        self.call(Method::POST, "/v1/captures", Some(&body)).await
    }

    /// What the model would get for `capture` (debugging; no suggestion is
    /// made).
    pub async fn llm_input(&self, capture: &CapturePayload) -> Result<LlmInput> {
        let body = LlmInputRequest {
            capture: capture.clone(),
        };
        self.call(Method::POST, "/v1/debug/llm-input", Some(&body))
            .await
    }

    pub async fn accept(&self, suggestion: Uuid, draft: &TaskDraft) -> Result<AcceptResponse> {
        let body = AcceptRequest {
            draft: draft.clone(),
        };
        self.call(
            Method::POST,
            &format!("/v1/suggestions/{suggestion}/accept"),
            Some(&body),
        )
        .await
    }

    pub async fn dismiss(&self, suggestion: Uuid) -> Result<Suggestion> {
        self.call::<(), _>(
            Method::POST,
            &format!("/v1/suggestions/{suggestion}/dismiss"),
            None,
        )
        .await
    }

    pub async fn pending(&self) -> Result<Vec<Suggestion>> {
        self.call::<(), _>(Method::GET, "/v1/suggestions?status=pending", None)
            .await
    }
}
