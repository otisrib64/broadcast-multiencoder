use axum::extract::ws::{Message, WebSocket};
use axum::extract::{Path, State, WebSocketUpgrade};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use bme_core::{
    AudioGainMatrix, AudioMappingStatus, AudioMappingUpdate, DelayConfig, DestinationAction,
    EngineCommand, OutputBufferConfig,
};
use bme_service::{protect, ApiToken};
use serde_json::json;

use crate::metrics::render_prometheus;
use crate::store::{ControlError, ControlStore};
use crate::{ContingencyCommand, EngineError, ProgramSummary};

impl IntoResponse for ControlError {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::ProgramNotFound(_) | Self::DestinationNotFound { .. } => StatusCode::NOT_FOUND,
            Self::EngineNotConfigured(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::Engine(EngineError::Rejected(_)) => StatusCode::UNPROCESSABLE_ENTITY,
            Self::Engine(EngineError::Unreachable(_)) => StatusCode::BAD_GATEWAY,
        };
        let body = json!({ "error": bme_core::redact_secrets(&self.to_string()) });
        (status, Json(body)).into_response()
    }
}

type ProgramResult = Result<Json<ProgramSummary>, ControlError>;

async fn healthz(State(store): State<ControlStore>) -> impl IntoResponse {
    Json(json!({ "status": "ok", "programs": store.list_programs().len() }))
}

async fn list_programs(State(store): State<ControlStore>) -> impl IntoResponse {
    Json(store.list_programs())
}

async fn get_program(State(store): State<ControlStore>, Path(id): Path<String>) -> ProgramResult {
    store.get_program(&id).map(Json)
}

async fn start_program(State(store): State<ControlStore>, Path(id): Path<String>) -> ProgramResult {
    store.execute(&id, EngineCommand::Start).await.map(Json)
}

async fn stop_program(State(store): State<ControlStore>, Path(id): Path<String>) -> ProgramResult {
    store.execute(&id, EngineCommand::Stop).await.map(Json)
}

async fn set_contingency(
    State(store): State<ControlStore>,
    Path(id): Path<String>,
    Json(ContingencyCommand { mode }): Json<ContingencyCommand>,
) -> ProgramResult {
    let command = EngineCommand::SetContingency { mode };
    store.execute(&id, command).await.map(Json)
}

async fn patch_delays(
    State(store): State<ControlStore>,
    Path(id): Path<String>,
    Json(delays): Json<DelayConfig>,
) -> ProgramResult {
    let command = EngineCommand::SetDelays { delays };
    store.execute(&id, command).await.map(Json)
}

async fn patch_output_buffer(
    State(store): State<ControlStore>,
    Path(id): Path<String>,
    Json(output_buffer): Json<OutputBufferConfig>,
) -> ProgramResult {
    let command = EngineCommand::SetOutputBuffer { output_buffer };
    store.execute(&id, command).await.map(Json)
}

async fn patch_audio_matrix(
    State(store): State<ControlStore>,
    Path(id): Path<String>,
    Json(update): Json<AudioGainMatrix>,
) -> ProgramResult {
    let command = EngineCommand::SetGain { update };
    store.execute(&id, command).await.map(Json)
}

async fn get_audio_mapping(
    State(store): State<ControlStore>,
    Path(id): Path<String>,
) -> Result<Json<AudioMappingStatus>, ControlError> {
    store.audio_mapping(&id).await.map(Json)
}

async fn put_audio_mapping(
    State(store): State<ControlStore>,
    Path(id): Path<String>,
    Json(update): Json<AudioMappingUpdate>,
) -> ProgramResult {
    let command = EngineCommand::SetAudioMapping { update };
    store.execute(&id, command).await.map(Json)
}

async fn reset_audio_mapping(
    State(store): State<ControlStore>,
    Path(id): Path<String>,
) -> ProgramResult {
    let command = EngineCommand::ResetAudioMapping;
    store.execute(&id, command).await.map(Json)
}

async fn destination_action(
    State(store): State<ControlStore>,
    Path((program, id, action)): Path<(String, String, DestinationAction)>,
) -> ProgramResult {
    let command = EngineCommand::Destination { id, action };
    store.execute(&program, command).await.map(Json)
}

async fn prometheus_metrics(State(store): State<ControlStore>) -> impl IntoResponse {
    let content_type = "text/plain; version=0.0.4; charset=utf-8";
    let body = render_prometheus(&store.list_programs());
    ([(header::CONTENT_TYPE, content_type)], body)
}

async fn ws_events(ws: WebSocketUpgrade, State(store): State<ControlStore>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| stream_events(socket, store))
}

async fn send_snapshot(socket: &mut WebSocket, store: &ControlStore) -> Result<(), axum::Error> {
    let payload = json!({ "event": "snapshot", "programs": store.list_programs() });
    socket.send(Message::Text(payload.to_string().into())).await
}

/// Sends the full state on connect and after every change.
async fn stream_events(mut socket: WebSocket, store: ControlStore) {
    let mut changes = store.subscribe();
    if send_snapshot(&mut socket, &store).await.is_err() {
        return;
    }
    loop {
        tokio::select! {
            changed = changes.changed() => {
                if changed.is_err() || send_snapshot(&mut socket, &store).await.is_err() {
                    return;
                }
            }
            // Reading is what answers pings and notices a client that went away.
            received = socket.recv() => {
                if !matches!(received, Some(Ok(_))) {
                    return;
                }
            }
        }
    }
}

/// Builds the Companion, Web UI, and Prometheus router; only `/healthz` is open.
pub fn build_router(store: ControlStore, token: Option<ApiToken>) -> Router {
    let api = Router::new()
        .route("/api/v1/programs", get(list_programs))
        .route("/api/v1/programs/{id}", get(get_program))
        .route("/api/v1/programs/{id}/start", post(start_program))
        .route("/api/v1/programs/{id}/stop", post(stop_program))
        .route("/api/v1/programs/{id}/contingency", post(set_contingency))
        .route("/api/v1/programs/{id}/delays", patch(patch_delays))
        .route(
            "/api/v1/programs/{id}/output-buffer",
            patch(patch_output_buffer),
        )
        .route(
            "/api/v1/programs/{id}/destinations/{dest_id}/{action}",
            post(destination_action),
        )
        .route(
            "/api/v1/programs/{id}/audio/matrix",
            patch(patch_audio_matrix),
        )
        .route(
            "/api/v1/programs/{id}/audio/mapping",
            get(get_audio_mapping)
                .put(put_audio_mapping)
                .delete(reset_audio_mapping),
        )
        .route("/api/v1/events", get(ws_events))
        .route("/metrics", get(prometheus_metrics))
        .with_state(store.clone());
    let health = Router::new()
        .route("/healthz", get(healthz))
        .with_state(store);
    protect(api, token).merge(health)
}
