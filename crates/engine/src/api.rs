//! Local HTTP interface for one engine. Request handlers read the program’s
//! current state and submit commands while streaming threads handle media.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bme_core::{CoreError, EngineCommand, EngineStatus, ProgramConfig};
use bme_service::events::{history, EventPage, EventQuery};
use bme_service::{error_body, protect, ApiToken, MAPPING_CHANGED};
use serde_json::{json, Value};
use tokio::time::{sleep, Instant};

use crate::engine::Engine;
use crate::program::encoder;

/// Within the time that `bme-control` waits for a command.
const SAVE_WAIT: Duration = Duration::from_secs(1);

async fn status(State(engine): State<Arc<Engine>>) -> Json<EngineStatus> {
    Json(engine.status())
}

async fn config(State(engine): State<Arc<Engine>>) -> Json<ProgramConfig> {
    Json(engine.config().clone())
}

async fn events(Query(query): Query<EventQuery>) -> Json<EventPage> {
    Json(query.read(history()))
}

async fn info(State(engine): State<Arc<Engine>>) -> Json<Value> {
    Json(json!({
        "program_id": engine.program_id(),
        "version": env!("CARGO_PKG_VERSION"),
        "run_id": history().run_id(),
        "encoders": encoder::available(),
    }))
}

async fn command(
    State(engine): State<Arc<Engine>>,
    headers: axum::http::HeaderMap,
    Json(command): Json<EngineCommand>,
) -> Response {
    if headers
        .get("x-bme-program-id")
        .is_some_and(|id| id.as_bytes() != engine.program_id().as_bytes())
    {
        return (
            StatusCode::CONFLICT,
            error_body("program_mismatch", "program mismatch"),
        )
            .into_response();
    }
    // Do not delay emergency changes such as showing the standby image or muting sound.
    let changes_stops = matches!(
        command,
        EngineCommand::Start | EngineCommand::Stop | EngineCommand::Destination { .. }
    );
    match engine.execute(command) {
        Ok(()) => {
            if changes_stops {
                wait_for_stops(&engine).await;
            }
            Json(engine.status()).into_response()
        }
        Err(err) => {
            let (status, code) = match err {
                CoreError::ShuttingDown => (StatusCode::SERVICE_UNAVAILABLE, "shutting_down"),
                CoreError::MappingChanged => (StatusCode::CONFLICT, MAPPING_CHANGED),
                _ => (StatusCode::UNPROCESSABLE_ENTITY, "command_rejected"),
            };
            (status, error_body(code, &err.to_string())).into_response()
        }
    }
}

/// Commands have already been accepted. Poll briefly so the reply can include
/// the save result. Check `recovery.stops` even on a successful HTTP response.
async fn wait_for_stops(engine: &Engine) {
    let deadline = Instant::now() + SAVE_WAIT;
    while engine.is_saving_stops() && Instant::now() < deadline {
        sleep(Duration::from_millis(5)).await;
    }
}

/// Mount program routes with optional token checks. When `token` is `None`,
/// `protect` still enforces loopback and browser origin checks. The public
/// health route reports HTTP availability even while the input is down.
/// `/v1/command` returns 409 on `x-bme-program-id` mismatch or a stale mapping edit, 503 during
/// shutdown, and 422 on other command errors.
pub fn router(engine: Arc<Engine>, token: Option<ApiToken>) -> Router {
    let api = Router::new()
        .route("/v1/info", get(info))
        .route("/v1/status", get(status))
        .route("/v1/config", get(config))
        .route("/v1/events", get(events))
        .route("/v1/command", post(command))
        .with_state(engine);
    // Media health is judged by the supervisor, which exits when the encoder wedges.
    let health = Router::new().route("/healthz", get(|| async { "ok" }));
    protect(api, token).merge(health)
}
