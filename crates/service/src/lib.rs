//! Process boundary shared by `bme-engine` and `bme-control`: bearer-token auth,
//! fail-closed bind policy, shutdown signals, and single-line JSON logs.
//!
//! Sits around the HTTP APIs and outside the media path. Stderr writes run on a
//! dedicated thread and never block encoding or streaming; event recording locks
//! the `EventHistory` mutex and serializes JSON on the caller thread.
//! Without `BME_API_TOKEN`, servers bind only to loopback and still reject
//! cross-site browser requests.

pub mod events;

use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, LazyLock};
use std::thread;
use std::time::Duration;

use axum::body::to_bytes;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::uri::Authority;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode, Uri};
use axum::middleware::{from_fn, from_fn_with_state, Next};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use events::{unix_ms, Event};

/// Env var holding the shared HTTP bearer token (at least 16 printable non-space ASCII chars).
pub const TOKEN_ENV: &str = "BME_API_TOKEN";
const MIN_TOKEN_LEN: usize = 16;
/// Several times the largest audio mapping.
const MAX_BODY_BYTES: usize = 1024 * 1024;
const MAX_ERROR_BYTES: usize = 64 * 1024;

/// Log and event severity, serialized as `"INFO"`, `"WARN"`, or `"ERROR"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Level {
    Info,
    Warn,
    Error,
}

const LOG_QUEUE_LINES: usize = 1024;

enum LogMessage {
    Line(String),
    Flush(SyncSender<()>),
}

/// Writes lines from its own thread. Whoever reads our stderr may stop reading (a full disk under
/// the container log, a paused terminal), and the write then blocks for as long as that lasts.
struct Logger {
    queue: SyncSender<LogMessage>,
    dropped: Arc<AtomicU64>,
}

impl Logger {
    fn start(output: impl Write + Send + 'static) -> Self {
        let (queue, messages) = sync_channel(LOG_QUEUE_LINES);
        let dropped = Arc::new(AtomicU64::new(0));
        let dropped_lines = dropped.clone();
        // Without the thread every line is counted as dropped; the program goes on.
        let _ = thread::Builder::new()
            .name("log".into())
            .spawn(move || write_lines(output, &messages, &dropped_lines));
        Self { queue, dropped }
    }

    fn write(&self, line: String) {
        if self.queue.try_send(LogMessage::Line(line)).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn flush(&self, timeout: Duration) {
        let (done, flushed) = sync_channel(1);
        // Drop the flush if the queue is already full, so shutdown never hangs on a stuck reader.
        if self.queue.try_send(LogMessage::Flush(done)).is_ok() {
            let _ = flushed.recv_timeout(timeout);
        }
    }
}

fn write_lines(mut output: impl Write, messages: &Receiver<LogMessage>, dropped: &AtomicU64) {
    for message in messages {
        match message {
            // A closed stderr must never take the program off air.
            LogMessage::Line(line) => {
                let _ = writeln!(output, "{line}");
            }
            LogMessage::Flush(done) => {
                let _ = done.send(());
            }
        }
        let lost = dropped.swap(0, Ordering::Relaxed);
        if lost > 0 {
            // Written to stderr only, not recorded in EventHistory.
            let event = new_event(Level::Warn, "log_lines_dropped", json!({ "lines": lost }));
            let line = log_line(&event);
            let _ = writeln!(output, "{line}");
        }
    }
}

static STDERR: LazyLock<Logger> = LazyLock::new(|| Logger::start(std::io::stderr()));

/// Queues one JSON log line for stderr and keeps it as an event.
///
/// Never blocks on stderr; briefly locks the event history mutex and serializes JSON
/// (lazy init on first call).
pub fn log_event(level: Level, operation: &str, fields: Value) {
    let event = new_event(level, operation, fields);
    STDERR.write(log_line(&event));
    events::history().record(event);
}

/// Call before the process exits, or the last lines are lost.
pub fn flush_logs() {
    STDERR.flush(Duration::from_secs(1));
}

fn new_event(level: Level, operation: &str, fields: Value) -> Event {
    let details = match fields {
        Value::Object(details) => details,
        _ => Map::new(),
    };
    Event {
        id: 0,
        at_ms: unix_ms(),
        level,
        kind: operation.to_owned(),
        program: details
            .get("program")
            .and_then(Value::as_str)
            .map(str::to_owned),
        details,
    }
}

/// Formats the stderr JSON line, renaming `at_ms` -> `ts_ms` and `kind` -> `operation`.
fn log_line(event: &Event) -> String {
    let mut line = Map::new();
    line.insert("ts_ms".into(), json!(event.at_ms));
    line.insert("level".into(), json!(event.level));
    line.insert("operation".into(), json!(event.kind));
    line.extend(event.details.clone());
    Value::Object(line).to_string()
}

/// Shared bearer token. `Debug` is intentionally not implemented.
#[derive(Clone)]
pub struct ApiToken(Arc<str>);

impl ApiToken {
    /// Validates `raw` as at least 16 printable ASCII non-space characters.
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
            Ok(_) | Err(std::env::VarError::NotPresent) => Ok(None),
            Err(err) => Err(format!("{TOKEN_ENV}: {err}")),
        }
    }

    /// Formats the token as an HTTP `Authorization` header value (`Bearer <token>`).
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

fn is_loopback(authority: &Authority) -> bool {
    let host = authority.host().trim_matches(['[', ']']);
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Browsers send `Origin` with a cross-site command and the attacker's name in `Host` after DNS
/// rebinding. Command-line clients send neither.
fn comes_from_this_machine(headers: &HeaderMap) -> bool {
    let text = |name| headers.get(name).map(|value| value.to_str().unwrap_or(""));
    let is_local_host = text(header::HOST)
        .is_none_or(|host| host.parse().is_ok_and(|authority| is_loopback(&authority)));
    let is_local_origin = text(header::ORIGIN).is_none_or(|origin| {
        let uri = origin.parse::<Uri>().ok();
        uri.is_some_and(|uri| uri.authority().is_some_and(is_loopback))
    });
    is_local_host && is_local_origin
}

async fn require_local_client(request: Request, next: Next) -> Response {
    if comes_from_this_machine(request.headers()) {
        return next.run(request).await;
    }
    let reason = format!("without {TOKEN_ENV}, only local clients are accepted");
    (StatusCode::FORBIDDEN, Json(json!({ "error": reason }))).into_response()
}

/// Requires the token on every route of `router`. `None` is possible on loopback only, and still
/// refuses web pages: any site the operator visits could otherwise command the program.
pub fn protect(router: Router, token: Option<ApiToken>) -> Router {
    let router = router.layer(DefaultBodyLimit::max(MAX_BODY_BYTES));
    let router = match token {
        Some(token) => router.layer(from_fn_with_state(token, require_token)),
        None => router.layer(from_fn(require_local_client)),
    };
    // Outermost layer so non-JSON framework refusals (405/413/415/422) return JSON too.
    router.layer(from_fn(explain_errors_in_json))
}

/// What the framework itself refuses, such as a malformed body, it explains in plain text.
async fn explain_errors_in_json(request: Request, next: Next) -> Response {
    let response = next.run(request).await;
    let status = response.status();
    let content_type = response.headers().get(header::CONTENT_TYPE);
    let is_json = content_type.is_some_and(|kind| kind.as_bytes() == b"application/json");
    if !status.is_client_error() || is_json {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let text = to_bytes(body, MAX_ERROR_BYTES).await.unwrap_or_default();
    let reason = if text.is_empty() {
        status.canonical_reason().unwrap_or_default().into()
    } else {
        String::from_utf8_lossy(&text)
    };
    let body = Json(json!({ "error": reason })).into_response();
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    Response::from_parts(parts, body.into_body())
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

/// Resolves on SIGINT or SIGTERM. Logs and returns at once if SIGTERM cannot be registered.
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

    #[tokio::test]
    async fn explains_every_refusal_in_json() {
        let accept = |Json(_): Json<bool>| async { "ok" };
        let router = protect(Router::new().route("/", axum::routing::post(accept)), None);
        for (method, body, code) in [("POST", "{", 415), ("GET", "", 405)] {
            let request = Request::builder().method(method).uri("/");
            let request = request.body(Body::from(body)).unwrap();
            let response = router.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), code);
            assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
            let body = to_bytes(response.into_body(), MAX_ERROR_BYTES)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert!(!body["error"].as_str().unwrap().is_empty());
        }
    }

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

    async fn tokenless_status(host: Option<&str>, origin: Option<&str>) -> StatusCode {
        let router = protect(Router::new().route("/", get(|| async { "ok" })), None);
        let headers = [(header::HOST, host), (header::ORIGIN, origin)];
        let request = headers
            .into_iter()
            .filter_map(|(name, value)| Some((name, value?)))
            .fold(Request::builder().uri("/"), |r, (name, value)| {
                r.header(name, value)
            });
        let request = request.body(Body::empty()).unwrap();
        router.oneshot(request).await.unwrap().status()
    }

    #[tokio::test]
    async fn refuses_web_pages_when_there_is_no_token() {
        let local = Some("127.0.0.1:8080");
        let accepted = [
            (local, None),
            (None, None),
            (Some("localhost:8080"), Some("http://localhost:3000")),
            (Some("[::1]:8080"), Some("http://[::1]:8080")),
        ];
        for (host, origin) in accepted {
            let status = tokenless_status(host, origin).await;
            assert_eq!(status, StatusCode::OK, "{host:?} {origin:?}");
        }
        let refused = [
            (local, Some("https://attacker.example")),
            (local, Some("null")),
            (local, Some("http://127.0.0.1.attacker.example")),
            (Some("rebound.attacker.example:8080"), None),
        ];
        for (host, origin) in refused {
            let status = tokenless_status(host, origin).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{host:?} {origin:?}");
        }
    }

    /// A pipe whose reader stopped reading.
    struct Stuck;

    impl Write for Stuck {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            loop {
                std::thread::park();
            }
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn logging_never_waits_for_a_stuck_reader() {
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let logger = Logger::start(Stuck);
            for _ in 0..10 * LOG_QUEUE_LINES {
                logger.write("line".into());
            }
            logger.flush(Duration::from_millis(50));
            let _ = done.send(());
        });
        assert!(finished.recv_timeout(Duration::from_secs(5)).is_ok());
    }

    #[test]
    fn flushing_waits_for_every_line_already_logged() {
        #[derive(Clone, Default)]
        struct Shared(Arc<std::sync::Mutex<Vec<u8>>>);
        impl Write for Shared {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let output = Shared::default();
        let logger = Logger::start(output.clone());
        (0..100).for_each(|n| logger.write(n.to_string()));
        logger.flush(Duration::from_secs(5));
        let written = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
        assert_eq!(written.lines().count(), 100);
    }
}
