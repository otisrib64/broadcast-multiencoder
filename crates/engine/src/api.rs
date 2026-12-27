//! Local engine API: the engine is the only source of truth for its program.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bme_core::{EngineCommand, EngineStatus};
use bme_service::{protect, ApiToken};
use serde_json::json;

use crate::engine::Engine;

async fn status(State(engine): State<Arc<Engine>>) -> Json<EngineStatus> {
    Json(engine.status())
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
            Json(json!({"error":"program mismatch"})),
        )
            .into_response();
    }
    match engine.execute(command) {
        Ok(()) => Json(engine.status()).into_response(),
        Err(err) => {
            let body = Json(json!({ "error": err.to_string() }));
            (StatusCode::UNPROCESSABLE_ENTITY, body).into_response()
        }
    }
}

pub fn router(engine: Arc<Engine>, token: Option<ApiToken>) -> Router {
    let api = Router::new()
        .route("/v1/status", get(status))
        .route("/v1/command", post(command))
        .with_state(engine);
    // Media health is judged by the supervisor, which exits when the encoder wedges.
    let health = Router::new().route("/healthz", get(|| async { "ok" }));
    protect(api, token).merge(health)
}
