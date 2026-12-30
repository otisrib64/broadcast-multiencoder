//! Plain HTTP client for one engine on the internal network.
//! Status checks catch a wrong program ID. The engine checks the ID again
//! on commands. Other reads have no such check at the server.

use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{header, Method, Request, StatusCode, Uri};
use bme_core::{EngineCommand, EngineStatus, ProgramConfig};
use bme_service::events::EventPage;
use bme_service::ApiToken;
use http_body_util::{BodyExt, Limited};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde::de::DeserializeOwned;
use serde_json::Value;
use thiserror::Error;

/// Timeout for read-only engine polls and metadata fetches.
const STATUS_TIMEOUT: Duration = Duration::from_secs(1);
/// Timeout for commands; exceeds the engine's 1 s `SAVE_WAIT` for persisting destination stops.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(3);
/// The engine may return fewer events to stay within its page budget.
const EVENT_PAGE: usize = 100;
/// Response limit after allowing for the JSON envelope around a page of events.
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Failure returned when communicating with a `bme-engine` process.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum EngineError {
    /// Transport error, timeout, oversize/malformed body, unexpected HTTP status, or ID mismatch.
    #[error("engine unreachable: {0}")]
    Unreachable(String),
    /// Request returned HTTP 422 (rejected command or incompatible payload).
    #[error("engine rejected the command: {0}")]
    Rejected(String),
}

fn unreachable(err: impl std::fmt::Display) -> EngineError {
    EngineError::Unreachable(err.to_string())
}

/// `hyper` errors name only the phase; the operator needs the underlying cause.
fn with_cause(err: &dyn std::error::Error) -> String {
    err.source().map_or_else(
        || err.to_string(),
        |cause| format!("{err}: {}", with_cause(cause)),
    )
}

/// Asynchronous HTTP client bound to one program ID and one `bme-engine` origin.
#[derive(Clone)]
pub struct EngineClient {
    program_id: String,
    base: String,
    token: Option<ApiToken>,
    http: Client<HttpConnector, Body>,
}

impl EngineClient {
    /// Creates a client for one engine on the internal network (plain HTTP only, no TLS).
    ///
    /// `base` is an HTTP origin with no query or path beyond `/`.
    /// `token`, when present, is sent as a bearer header on every request.
    pub fn new(program_id: &str, base: &str, token: Option<ApiToken>) -> Result<Self, String> {
        let uri: Uri = base
            .parse()
            .map_err(|e| format!("invalid engine URL '{base}': {e}"))?;
        let is_origin = uri.scheme_str() == Some("http")
            && uri.authority().is_some()
            && uri.path() == "/"
            && uri.query().is_none();
        if !is_origin {
            return Err(format!("engine URL '{base}' must be http://host:port"));
        }
        Ok(Self {
            program_id: program_id.to_string(),
            base: base.trim_end_matches('/').to_string(),
            token,
            http: Client::builder(TokioExecutor::new()).build_http(),
        })
    }

    /// Returns the program ID this client expects the engine to serve.
    pub fn program_id(&self) -> &str {
        &self.program_id
    }

    /// Fetches current status, failing if the engine reports a different `program_id`.
    pub async fn status(&self) -> Result<EngineStatus, EngineError> {
        let request = self.request(Method::GET, "/v1/status", Body::empty())?;
        let status: EngineStatus = self.exchange(request, STATUS_TIMEOUT).await?;
        if status.program_id == self.program_id {
            return Ok(status);
        }
        Err(EngineError::Unreachable(format!(
            "address answers for program '{}', expected '{}'",
            status.program_id, self.program_id
        )))
    }

    /// Returns a snapshot after command acceptance. A destination can still be connecting.
    /// Allow one second for the status check and three for the command. HTTP 422 means
    /// `Rejected`. Other unsuccessful responses, including 503, mean `Unreachable`.
    pub async fn execute(&self, command: &EngineCommand) -> Result<EngineStatus, EngineError> {
        // A miswired address must never take another program off air.
        self.status().await?;
        let body = serde_json::to_vec(command).map_err(unreachable)?;
        let request = self.request(Method::POST, "/v1/command", Body::from(body))?;
        self.exchange(request, COMMAND_TIMEOUT).await
    }

    /// Checks status first, then reads the engine's config, which can differ from ours.
    pub async fn config(&self) -> Result<ProgramConfig, EngineError> {
        self.status().await?;
        let request = self.request(Method::GET, "/v1/config", Body::empty())?;
        self.exchange(request, STATUS_TIMEOUT).await
    }

    /// Checks status first, then reads engine metadata and registered encoder pairs.
    pub async fn info(&self) -> Result<Value, EngineError> {
        self.status().await?;
        let request = self.request(Method::GET, "/v1/info", Body::empty())?;
        self.exchange(request, STATUS_TIMEOUT).await
    }

    /// Read up to 100 events without another status check. A different `run_id`
    /// restarts the cursor at the beginning of the engine's retained history.
    pub async fn events(&self, run_id: u64, after: u64) -> Result<EventPage, EngineError> {
        let path = format!("/v1/events?run_id={run_id}&after={after}&limit={EVENT_PAGE}");
        let request = self.request(Method::GET, &path, Body::empty())?;
        self.exchange(request, STATUS_TIMEOUT).await
    }

    fn request(
        &self,
        method: Method,
        path: &str,
        body: Body,
    ) -> Result<Request<Body>, EngineError> {
        let mut builder = Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.base))
            // `bme-engine` also enforces this header on `POST /v1/command` (HTTP 409 on mismatch).
            .header("x-bme-program-id", &self.program_id)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = &self.token {
            builder = builder.header(header::AUTHORIZATION, token.header_value());
        }
        builder.body(body).map_err(unreachable)
    }

    async fn exchange<T: DeserializeOwned>(
        &self,
        request: Request<Body>,
        timeout: Duration,
    ) -> Result<T, EngineError> {
        let (code, body) = tokio::time::timeout(timeout, self.send(request))
            .await
            .map_err(|_| unreachable(format!("no answer within {} ms", timeout.as_millis())))??;
        match code {
            StatusCode::OK => serde_json::from_slice(&body).map_err(unreachable),
            StatusCode::UNPROCESSABLE_ENTITY => Err(EngineError::Rejected(error_message(&body))),
            other => Err(unreachable(format!(
                "HTTP {other}: {}",
                error_message(&body)
            ))),
        }
    }

    async fn send(&self, request: Request<Body>) -> Result<(StatusCode, Bytes), EngineError> {
        let response = self
            .http
            .request(request)
            .await
            .map_err(|err| unreachable(with_cause(&err)))?;
        let code = response.status();
        let body = Limited::new(response.into_body(), MAX_RESPONSE_BYTES)
            .collect()
            .await
            .map_err(unreachable)?;
        Ok((code, body.to_bytes()))
    }
}

fn error_message(body: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| value["error"].as_str().map(str::to_string))
        .unwrap_or_else(|| "no reason given".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_plain_http_origins() {
        assert!(EngineClient::new("p", "http://pgm1:9100", None).is_ok());
        assert!(EngineClient::new("p", "http://127.0.0.1:9100/", None).is_ok());
        for base in ["pgm1:9100", "https://pgm1:9100", "http://pgm1:9100/v1", ""] {
            assert!(EngineClient::new("p", base, None).is_err(), "{base}");
        }
    }
}
