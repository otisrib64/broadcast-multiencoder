//! Serve cached program state over HTTP and WebSocket. Server-Sent Events (SSE)
//! replay the control process's history, including events copied from engines.
//! Commands and fresh mapping, config and info reads go to the engine.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use axum::extract::{Path, Query, State, WebSocketUpgrade};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::sse::{self, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use bme_core::{
    AudioGainMatrix, AudioMappingStatus, AudioMappingUpdate, DelayConfig, DestinationAction,
    EngineCommand, OutputBufferConfig, ProgramConfig,
};
use bme_service::events::{history, Event, EventPage, EventQuery};
use bme_service::{protect, ApiToken};
use futures_util::stream;
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch, Semaphore};
use tokio::time::timeout;

use crate::metrics::render_prometheus;
use crate::store::{ControlError, ControlStore};
use crate::{ContingencyCommand, EngineError, ProgramAlarm, ProgramSummary};

// Process-wide concurrency caps on live WebSocket state and SSE event readers (HTTP 429 above).
static STATE_READERS: Semaphore = Semaphore::const_new(64);
static EVENT_READERS: Semaphore = Semaphore::const_new(64);
/// Limit each WebSocket send or enqueue into the SSE channel.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
const OPENAPI: &str = include_str!("../openapi.yaml");

impl IntoResponse for ControlError {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::ProgramNotFound(_) | Self::DestinationNotFound { .. } => StatusCode::NOT_FOUND,
            Self::EngineNotConfigured(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::Engine(EngineError::Rejected(_)) => StatusCode::UNPROCESSABLE_ENTITY,
            Self::Engine(EngineError::Unreachable(_)) => StatusCode::BAD_GATEWAY,
        };
        // Strip known URL/SRT/RTMP secret patterns before returning error text.
        let body = json!({ "error": bme_core::redact_secrets(&self.to_string()) });
        (status, Json(body)).into_response()
    }
}

type ProgramResult = Result<Json<ProgramSummary>, ControlError>;

/// Builds the Companion, Web UI, and Prometheus router; only `/healthz` is open.
///
/// With `token = Some(_)`, every protected route requires a matching bearer token.
/// With `token = None`, `bme_service::protect` still rejects non-loopback `Host`/`Origin`.
pub fn build_router(store: ControlStore, token: Option<ApiToken>) -> Router {
    let api = Router::new()
        .route("/api/v1/programs", get(list_programs))
        .route("/api/v1/programs/{id}", get(get_program))
        .route("/api/v1/programs/{id}/config", get(get_config))
        .route("/api/v1/programs/{id}/info", get(get_engine_info))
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
        .route("/api/v1/info", get(info))
        .route("/api/v1/openapi.yaml", get(openapi))
        .route("/api/v1/alarms", get(list_alarms))
        .route("/api/v1/events", get(ws_events))
        .route("/api/v1/events/history", get(event_history))
        .route("/api/v1/events/stream", get(stream_history))
        .route("/metrics", get(prometheus_metrics))
        .with_state(store.clone());
    let health = Router::new()
        .route("/healthz", get(healthz))
        .with_state(store);
    protect(api, token).merge(health)
}

/// Liveness probe only; does not poll engines.
async fn healthz(State(store): State<ControlStore>) -> impl IntoResponse {
    Json(json!({ "status": "ok", "programs": store.list_programs().len() }))
}

async fn list_programs(State(store): State<ControlStore>) -> impl IntoResponse {
    Json(store.list_programs())
}

async fn info(State(store): State<ControlStore>) -> Json<Value> {
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "run_id": history().run_id(),
        "programs": store.list_programs().len(),
    }))
}

async fn openapi() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "application/yaml")], OPENAPI)
}

async fn list_alarms(State(store): State<ControlStore>) -> Json<Vec<ProgramAlarm>> {
    Json(store.alarms())
}

async fn event_history(Query(query): Query<EventQuery>) -> Json<EventPage> {
    Json(query.read(history()))
}

/// Reads the loaded config straight from the engine (not mirrored in `ControlStore`).
async fn get_config(
    State(store): State<ControlStore>,
    Path(id): Path<String>,
) -> Result<Json<ProgramConfig>, ControlError> {
    store.config(&id).await.map(Json)
}

async fn get_engine_info(
    State(store): State<ControlStore>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ControlError> {
    store.info(&id).await.map(Json)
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

/// Replaces both delays; omitted `video_ms` or `audio_ms` resets to 0 via `#[serde(default)]`.
async fn patch_delays(
    State(store): State<ControlStore>,
    Path(id): Path<String>,
    Json(delays): Json<DelayConfig>,
) -> ProgramResult {
    let command = EngineCommand::SetDelays { delays };
    store.execute(&id, command).await.map(Json)
}

/// Sets output buffer state; omitted `ms` resets to default 50 via `#[serde(default)]`.
async fn patch_output_buffer(
    State(store): State<ControlStore>,
    Path(id): Path<String>,
    Json(output_buffer): Json<OutputBufferConfig>,
) -> ProgramResult {
    let command = EngineCommand::SetOutputBuffer { output_buffer };
    store.execute(&id, command).await.map(Json)
}

/// Updates or mutes one matrix cell (unlike `PUT /audio/mapping`, which replaces destinations).
async fn patch_audio_matrix(
    State(store): State<ControlStore>,
    Path(id): Path<String>,
    Json(update): Json<AudioGainMatrix>,
) -> ProgramResult {
    let command = EngineCommand::SetGain { update };
    store.execute(&id, command).await.map(Json)
}

/// Fetch a fresh mapping. Another operator can still edit it between GET and PUT.
async fn get_audio_mapping(
    State(store): State<ControlStore>,
    Path(id): Path<String>,
) -> Result<Json<AudioMappingStatus>, ControlError> {
    store.audio_mapping(&id).await.map(Json)
}

/// Replace all tracks of each listed destination. Omitted destinations keep their mixes.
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

/// Where the reader stopped: `Last-Event-ID`, sent by browsers, or the query as fallback.
///
/// Malformed `Last-Event-ID` values (not `<u64>.<u64>`) fall back to `query`.
fn resume_point(headers: &HeaderMap, query: EventQuery) -> EventQuery {
    let last = headers.get("last-event-id").and_then(|id| id.to_str().ok());
    let ids = last.and_then(|id| id.split_once('.'));
    let parsed = ids.and_then(|(run, id)| Some((run.parse().ok()?, id.parse().ok()?)));
    parsed.map_or(query, |(run_id, after)| EventQuery {
        run_id: Some(run_id),
        after,
        limit: None,
    })
}

enum StreamItem {
    Event(Arc<Event>),
    /// So many events before the next one are no longer kept.
    Missed(u64),
}

impl StreamItem {
    fn to_message(&self) -> Result<sse::Event, axum::Error> {
        match self {
            Self::Event(event) => sse::Event::default()
                .id(format!("{}.{}", history().run_id(), event.id))
                .json_data(&**event),
            Self::Missed(events) => sse::Event::default()
                .event("missed")
                .json_data(json!({ "events": events })),
        }
    }
}

struct EventReader {
    waiting: VecDeque<StreamItem>,
    next: EventQuery,
    changes: watch::Receiver<u64>,
}

impl EventReader {
    async fn next(&mut self) -> Option<StreamItem> {
        loop {
            if let Some(item) = self.waiting.pop_front() {
                return Some(item);
            }
            // Clear pending watch notification before reading so concurrent records are not missed.
            self.changes.borrow_and_update();
            let page = self.next.read(history());
            self.next.run_id = Some(page.run_id);
            self.next.after = page.next_after;
            if page.missed > 0 {
                self.waiting.push_back(StreamItem::Missed(page.missed));
            }
            let events = page.events.into_iter().map(StreamItem::Event);
            self.waiting.extend(events);
            if self.waiting.is_empty() {
                self.changes.changed().await.ok()?;
            }
        }
    }
}

async fn stream_history(Query(query): Query<EventQuery>, headers: HeaderMap) -> Response {
    let Ok(permit) = EVENT_READERS.try_acquire() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let mut reader = EventReader {
        waiting: VecDeque::new(),
        next: resume_point(&headers, query),
        changes: history().watch(),
    };
    // On timeout the producer exits. Queued events can still drain before EOF.
    let (sender, receiver) = mpsc::channel(16);
    tokio::spawn(async move {
        let _permit = permit;
        loop {
            let event = tokio::select! {
                event = reader.next() => event,
                () = sender.closed() => return,
            };
            let Some(event) = event else { return };
            if !matches!(timeout(SEND_TIMEOUT, sender.send(event)).await, Ok(Ok(()))) {
                return;
            }
        }
    });
    let events = stream::unfold(receiver, |mut receiver| async {
        let item: StreamItem = receiver.recv().await?;
        Some((item.to_message(), receiver))
    });
    Sse::new(events)
        .keep_alive(KeepAlive::default())
        .into_response()
}

async fn ws_events(ws: WebSocketUpgrade, State(store): State<ControlStore>) -> impl IntoResponse {
    let Ok(permit) = STATE_READERS.try_acquire() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    ws.max_message_size(65536)
        .max_frame_size(65536)
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            stream_events(socket, store).await;
        })
        .into_response()
}

async fn send_snapshot(socket: &mut WebSocket, store: &ControlStore) -> bool {
    let payload = json!({ "event": "snapshot", "programs": store.list_programs() });
    matches!(
        timeout(
            SEND_TIMEOUT,
            socket.send(Message::Text(payload.to_string().into()))
        )
        .await,
        Ok(Ok(()))
    )
}

async fn stream_events(mut socket: WebSocket, store: ControlStore) {
    let mut changes = store.subscribe();
    if !send_snapshot(&mut socket, &store).await {
        return;
    }
    loop {
        tokio::select! {
            changed = changes.changed() => {
                // Sleep briefly so updates from independent program pollers share one snapshot.
                tokio::time::sleep(Duration::from_millis(500)).await;
                changes.borrow_and_update();
                if changed.is_err() || !send_snapshot(&mut socket, &store).await {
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
