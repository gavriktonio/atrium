//! A gate in front of this machine's Ollama for other machines (the hub's
//! email classifier and AI guesses). Ollama takes no token, and whoever
//! reaches its port may also create, copy, delete and pull models: replace
//! the Qwen the local chats run with one whose system prompt is someone
//! else's, and those chats have shell tools. `tailscale serve` publishes
//! this gate instead of Ollama's port, and it passes on only the calls
//! Atrium makes (docs/deploy.md#ai-on-the-mac).
//!
//! [`refuse_web_pages`] also guards the work-mail classifier's endpoint.

use std::net::IpAddr;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::OllamaGateSettings;

/// The Ollama calls the gate passes on: what `atrium-ai` sends.
pub const ALLOWED: &[(Method, &str)] = &[
    (Method::GET, "/api/tags"),
    (Method::GET, "/api/ps"),
    (Method::POST, "/api/chat"),
    (Method::POST, "/api/embed"),
];

/// Longest request passed on; an email's prompt is well under it.
const MAX_REQUEST: usize = 4 * 1024 * 1024;
/// A cold 27b with a long prompt is slow; the caller sets its own timeout.
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(600);

/// Whether the gate passes `method path` on.
pub fn allowed(method: &Method, path: &str) -> bool {
    ALLOWED.iter().any(|(m, p)| m == method && *p == path)
}

/// Whether a `Host` header names this machine by address (or
/// `localhost`), as tools do. A web page that rebinds its own domain to
/// 127.0.0.1 still sends that domain.
fn host_is_an_address(host: &str) -> bool {
    if host.parse::<IpAddr>().is_ok() {
        return true;
    }
    let name = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => match host.rsplit_once(':') {
            Some((name, port)) if port.chars().all(|c| c.is_ascii_digit()) => name,
            _ => host,
        },
    };
    name.eq_ignore_ascii_case("localhost") || name.parse::<IpAddr>().is_ok()
}

/// Whether a request may come from a web page: it carries an `Origin`, or
/// a `Host` that is a name rather than an address.
pub fn from_a_web_page(headers: &HeaderMap) -> bool {
    let host = headers
        .get(header::HOST)
        .map(|h| h.to_str().map(host_is_an_address).unwrap_or(false));
    headers.contains_key(header::ORIGIN) || host == Some(false)
}

/// Middleware: 403 for [`from_a_web_page`]. The local endpoints take no
/// token, so a page in a browser on this machine must not reach them.
pub async fn refuse_web_pages(req: Request, next: Next) -> Response {
    if from_a_web_page(req.headers()) {
        return (
            StatusCode::FORBIDDEN,
            "not from a web page: call this from a tool, by address",
        )
            .into_response();
    }
    next.run(req).await
}

#[derive(Clone)]
struct Gate {
    http: reqwest::Client,
    ollama: String,
}

async fn pass_on(
    State(g): State<Gate>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path();
    if !allowed(&method, path) {
        tracing::warn!(%method, path, "ollama gate: refused");
        return (
            StatusCode::FORBIDDEN,
            format!("the gate passes on only {}", allowed_list()),
        )
            .into_response();
    }
    let mut req = g
        .http
        .request(method, format!("{}{path}", g.ollama))
        .body(body);
    if let Some(ct) = headers.get(header::CONTENT_TYPE) {
        req = req.header(header::CONTENT_TYPE, ct);
    }
    let res = match req.send().await {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_GATEWAY, format!("ollama: {e}")).into_response(),
    };
    let status = StatusCode::from_u16(res.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let ct = res.headers().get(header::CONTENT_TYPE).cloned();
    match res.bytes().await {
        Ok(b) => {
            let mut out = Response::new(Body::from(b));
            *out.status_mut() = status;
            if let Some(ct) = ct {
                out.headers_mut().insert(header::CONTENT_TYPE, ct);
            }
            out
        }
        Err(e) => (StatusCode::BAD_GATEWAY, format!("ollama: {e}")).into_response(),
    }
}

fn allowed_list() -> String {
    ALLOWED
        .iter()
        .map(|(m, p)| format!("{m} {p}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The gate's routes, passing on to `ollama_url`.
pub fn router(ollama_url: &str) -> axum::Router {
    let gate = Gate {
        http: reqwest::Client::builder()
            .timeout(UPSTREAM_TIMEOUT)
            .build()
            .unwrap_or_default(),
        ollama: ollama_url.trim_end_matches('/').to_owned(),
    };
    axum::Router::new()
        .fallback(pass_on)
        .layer(axum::middleware::from_fn(refuse_web_pages))
        .layer(DefaultBodyLimit::max(MAX_REQUEST))
        .with_state(gate)
}

/// Serves the gate while the app runs, as `edge.yaml` says at start.
pub async fn run(s: OllamaGateSettings) {
    let listen = s.listen.trim();
    if listen.is_empty() {
        return;
    }
    match tokio::net::TcpListener::bind(listen).await {
        Ok(listener) => {
            tracing::info!(listen, ollama = %s.ollama_url, "ollama gate listening");
            if let Err(e) = axum::serve(listener, router(&s.ollama_url)).await {
                tracing::warn!(error = %e, "ollama gate stopped");
            }
        }
        Err(e) => tracing::warn!(listen, error = %e, "ollama gate cannot listen"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn hosts_by_address_are_tools_and_names_are_pages() {
        for ok in [
            "127.0.0.1:11435",
            "100.64.102.74:11434",
            "localhost:7412",
            "[::1]:7412",
            "::1",
            "127.0.0.1",
        ] {
            assert!(host_is_an_address(ok), "{ok}");
        }
        for page in [
            "evil.example:11435",
            "evil.example",
            "antons-macbook-pro:11434",
            "",
        ] {
            assert!(!host_is_an_address(page), "{page}");
        }
        let mut h = HeaderMap::new();
        assert!(!from_a_web_page(&h), "no Host at all: a tool");
        h.insert(header::HOST, "127.0.0.1:7412".parse().unwrap());
        assert!(!from_a_web_page(&h));
        h.insert(header::ORIGIN, "http://127.0.0.1:7412".parse().unwrap());
        assert!(from_a_web_page(&h), "a page sends an Origin");
    }

    async fn call(app: &axum::Router, m: &str, uri: &str, host: &str) -> (StatusCode, String) {
        use tower::ServiceExt;
        let req = axum::http::Request::builder()
            .method(m)
            .uri(uri)
            .header(header::HOST, host)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"model":"qwen"}"#))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn passes_on_inference_and_refuses_changes_to_models() {
        let ollama = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"message": {"content": "{}"}})),
            )
            .mount(&ollama)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/tags"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"models": []})),
            )
            .mount(&ollama)
            .await;
        let app = router(&ollama.uri());
        let host = "100.64.102.74:11434";

        let (status, body) = call(&app, "POST", "/api/chat", host).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("message"), "{body}");
        assert_eq!(call(&app, "GET", "/api/tags", host).await.0, StatusCode::OK);

        for (m, p) in [
            ("POST", "/api/create"),
            ("POST", "/api/copy"),
            ("DELETE", "/api/delete"),
            ("POST", "/api/pull"),
            ("POST", "/api/push"),
            ("POST", "/api/blobs/sha256:00"),
            ("GET", "/api/chat"),
            ("POST", "/api/generate"),
        ] {
            assert_eq!(
                call(&app, m, p, host).await.0,
                StatusCode::FORBIDDEN,
                "{m} {p}"
            );
        }
        assert_eq!(
            call(&app, "POST", "/api/chat", "rebound.example:11435")
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        let reached = ollama.received_requests().await.unwrap();
        assert_eq!(
            reached.len(),
            2,
            "only the chat and the tags reached Ollama"
        );
    }
}
