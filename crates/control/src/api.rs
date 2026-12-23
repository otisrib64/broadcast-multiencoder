use axum::extract::ws::{Message, WebSocket};
use axum::extract::{Path, State, WebSocketUpgrade};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use bme_core::{AudioGainMatrix, DelayConfig, ProgramTelemetryReport};
use serde_json::json;

use crate::metrics::render_prometheus;
use crate::state::{ControlError, ControlStore};
use crate::{ContingencyCommand, ControlEvent, DestinationAction};

fn map_error(err: ControlError) -> Response {
    let status = match &err {
        ControlError::ProgramNotFound(_) | ControlError::DestinationNotFound { .. } => {
            StatusCode::NOT_FOUND
        }
        ControlError::InvalidChannel { .. } | ControlError::InvalidDelay { .. } => {
            StatusCode::BAD_REQUEST
        }
    };
    let body = json!({ "error": bme_core::redact_secrets(&err.to_string()) });
    (status, Json(body)).into_response()
}

async fn healthz(State(store): State<ControlStore>) -> impl IntoResponse {
    let programs = store.list_programs();
    Json(json!({
        "status": "ok",
        "programs": programs.len(),
    }))
}

async fn list_programs(State(store): State<ControlStore>) -> impl IntoResponse {
    Json(store.list_programs())
}

async fn get_program(State(store): State<ControlStore>, Path(id): Path<String>) -> Response {
    match store.get_program(&id) {
        Ok(program) => Json(program).into_response(),
        Err(err) => map_error(err),
    }
}

async fn start_program(State(store): State<ControlStore>, Path(id): Path<String>) -> Response {
    match store.start_program(&id) {
        Ok(program) => Json(program).into_response(),
        Err(err) => map_error(err),
    }
}

async fn stop_program(State(store): State<ControlStore>, Path(id): Path<String>) -> Response {
    match store.stop_program(&id) {
        Ok(program) => Json(program).into_response(),
        Err(err) => map_error(err),
    }
}

async fn set_contingency(
    State(store): State<ControlStore>,
    Path(id): Path<String>,
    Json(cmd): Json<ContingencyCommand>,
) -> Response {
    match store.set_contingency(&id, cmd.mode) {
        Ok(program) => Json(program).into_response(),
        Err(err) => map_error(err),
    }
}

async fn patch_delays(
    State(store): State<ControlStore>,
    Path(id): Path<String>,
    Json(delays): Json<DelayConfig>,
) -> Response {
    match store.set_delays(&id, delays) {
        Ok(program) => Json(program).into_response(),
        Err(err) => map_error(err),
    }
}

async fn ingest_telemetry(
    State(store): State<ControlStore>,
    Path(id): Path<String>,
    Json(report): Json<ProgramTelemetryReport>,
) -> Response {
    match store.apply_telemetry(&id, report) {
        Ok(program) => Json(program).into_response(),
        Err(err) => map_error(err),
    }
}

async fn destination_action(
    State(store): State<ControlStore>,
    Path((program_id, dest_id, action)): Path<(String, String, DestinationAction)>,
) -> Response {
    match store.apply_destination_action(&program_id, &dest_id, action) {
        Ok(dest) => Json(dest).into_response(),
        Err(err) => map_error(err),
    }
}

async fn patch_audio_matrix(
    State(store): State<ControlStore>,
    Path(program_id): Path<String>,
    Json(update): Json<AudioGainMatrix>,
) -> Response {
    match store.apply_audio_matrix(&program_id, update) {
        Ok(applied) => Json(applied).into_response(),
        Err(err) => map_error(err),
    }
}

async fn prometheus_metrics(State(store): State<ControlStore>) -> Response {
    let body = render_prometheus(&store.list_programs());
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
        .into_response()
}

async fn ws_events(ws: WebSocketUpgrade, State(store): State<ControlStore>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| stream_events(socket, store))
}

async fn stream_events(mut socket: WebSocket, store: ControlStore) {
    let mut rx = store.subscribe();
    let snapshot = ControlEvent::Snapshot {
        programs: store.list_programs(),
    };
    if let Ok(payload) = serde_json::to_string(&snapshot) {
        if socket.send(Message::Text(payload.into())).await.is_err() {
            return;
        }
    }

    while let Ok(event) = rx.recv().await {
        let Ok(payload) = serde_json::to_string(&event) else {
            continue;
        };
        if socket.send(Message::Text(payload.into())).await.is_err() {
            break;
        }
    }
}

/// Builds the Companion, Web UI, and engine-telemetry HTTP/WebSocket router.
pub fn build_router(store: ControlStore) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/api/v1/programs", get(list_programs))
        .route("/api/v1/programs/{id}", get(get_program))
        .route("/api/v1/programs/{id}/start", post(start_program))
        .route("/api/v1/programs/{id}/stop", post(stop_program))
        .route("/api/v1/programs/{id}/contingency", post(set_contingency))
        .route("/api/v1/programs/{id}/delays", patch(patch_delays))
        .route(
            "/api/v1/programs/{id}/destinations/{dest_id}/{action}",
            post(destination_action),
        )
        .route(
            "/api/v1/programs/{id}/audio/matrix",
            patch(patch_audio_matrix),
        )
        .route(
            "/api/v1/internal/programs/{id}/telemetry",
            post(ingest_telemetry),
        )
        .route("/api/v1/events", get(ws_events))
        .route("/metrics", get(prometheus_metrics))
        .with_state(store)
}
