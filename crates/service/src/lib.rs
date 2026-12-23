//! Process boundary shared by `bme-engine` and `bme-control`: bearer-token auth,
//! fail-closed bind policy, shutdown signals, and single-line JSON logs.

use std::io::Write;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde_json::{json, Map, Value};

pub const TOKEN_ENV: &str = "BME_API_TOKEN";
const MIN_TOKEN_LEN: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

/// Writes one JSON log line to stderr. A closed stderr must never take the program off air.
pub fn log_event(level: Level, operation: &str, fields: Value) {
    let mut line = Map::new();
    let ts_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    line.insert("ts_ms".into(), json!(ts_ms));
    line.insert("level".into(), json!(format!("{level:?}").to_uppercase()));
    line.insert("operation".into(), json!(operation));
    if let Value::Object(extra) = fields {
        line.extend(extra);
    }
    let _ = writeln!(std::io::stderr().lock(), "{}", Value::Object(line));
}

/// Shared bearer token. `Debug` is intentionally not implemented.
#[derive(Clone)]
pub struct ApiToken(Arc<str>);

impl ApiToken {
    pub fn new(raw: &str) -> Result<Self, String> {
        if raw.len() < MIN_TOKEN_LEN || !raw.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(format!(
                "{TOKEN_ENV} must have at least {MIN_TOKEN_LEN} printable ASCII characters"
            ));
        }
        Ok(Self(raw.into()))
    }

    /// Reads the token from the environment; an empty value counts as absent.
    pub fn from_env() -> Result<Option<Self>, String> {
        match std::env::var(TOKEN_ENV) {
            Ok(raw) if !raw.is_empty() => Self::new(&raw).map(Some),
            _ => Ok(None),
        }
    }

    pub fn header_value(&self) -> String {
        format!("Bearer {}", self.0)
    }

    fn matches(&self, presented: &str) -> bool {
        let (expected, presented) = (self.0.as_bytes(), presented.as_bytes());
        // Constant time over the token so response timing does not reveal its prefix.
        expected.len() == presented.len()
            && expected
                .iter()
                .zip(presented)
                .fold(0u8, |diff, (a, b)| diff | (a ^ b))
                == 0
    }
}

async fn require_token(State(token): State<ApiToken>, request: Request, next: Next) -> Response {
    let presented = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    if presented.is_some_and(|value| token.matches(value)) {
        return next.run(request).await;
    }
    let body = Json(json!({ "error": "missing or invalid bearer token" }));
    (StatusCode::UNAUTHORIZED, body).into_response()
}

/// Requires the token on every route of `router`; `None` (loopback only) leaves it open.
pub fn protect(router: Router, token: Option<ApiToken>) -> Router {
    match token {
        Some(token) => router.layer(from_fn_with_state(token, require_token)),
        None => router,
    }
}

/// Refuses to expose an unauthenticated control surface beyond loopback.
pub fn check_exposure(bind: SocketAddr, token: Option<&ApiToken>) -> Result<(), String> {
    if bind.ip().is_loopback() || token.is_some() {
        return Ok(());
    }
    Err(format!(
        "refusing to bind {bind} without {TOKEN_ENV}: control routes would be unauthenticated"
    ))
}

/// Resolves on SIGINT or SIGTERM.
pub async fn shutdown_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    let mut terminate = match signal(SignalKind::terminate()) {
        Ok(stream) => stream,
        Err(err) => {
            log_event(
                Level::Error,
                "signal_handler",
                json!({ "error": err.to_string() }),
            );
            return;
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate.recv() => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::routing::get;
    use tower::ServiceExt;

    const TOKEN: &str = "0123456789abcdef-token";

    async fn status_with(header_value: Option<&str>) -> StatusCode {
        let router = protect(
            Router::new().route("/", get(|| async { "ok" })),
            Some(ApiToken::new(TOKEN).unwrap()),
        );
        let mut request = Request::builder().uri("/");
        if let Some(value) = header_value {
            request = request.header(header::AUTHORIZATION, value);
        }
        let request = request.body(Body::empty()).unwrap();
        router.oneshot(request).await.unwrap().status()
    }

    #[tokio::test]
    async fn accepts_only_the_exact_bearer_token() {
        let valid = format!("Bearer {TOKEN}");
        assert_eq!(status_with(Some(&valid)).await, StatusCode::OK);
        for rejected in [None, Some("Bearer nope"), Some(TOKEN), Some("Bearer ")] {
            assert_eq!(status_with(rejected).await, StatusCode::UNAUTHORIZED);
        }
    }

    #[test]
    fn refuses_unauthenticated_exposure_beyond_loopback() {
        let token = ApiToken::new(TOKEN).unwrap();
        let public: SocketAddr = "0.0.0.0:8080".parse().unwrap();
        let local: SocketAddr = "127.0.0.1:8080".parse().unwrap();
        assert!(check_exposure(public, None).is_err());
        assert!(check_exposure(public, Some(&token)).is_ok());
        assert!(check_exposure(local, None).is_ok());
        assert!(ApiToken::new("short").is_err());
    }
}
