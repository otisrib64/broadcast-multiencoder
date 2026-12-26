//! Exercises the control API against a fake engine speaking the real wire contract over TCP.

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::http::{Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bme_control::{build_router, ControlStore, EngineClient};
use bme_core::{
    AudioMapping, AudioMappingStatus, DestinationState, DestinationStatus, EngineCommand,
    EngineStatus, IngestHealth, MappingStorage, ProgramConfig,
};
use bme_service::{protect, ApiToken};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tower::ServiceExt;

const TOKEN: &str = "integration-token-0123";
const UNUSED_ADDRESS: &str = "http://127.0.0.1:1";

fn token() -> ApiToken {
    ApiToken::new(TOKEN).expect("valid token")
}

fn example_config() -> ProgramConfig {
    let yaml = include_str!("../../../config/examples/program-example.yaml");
    ProgramConfig::from_yaml_str(yaml).expect("valid example config")
}

fn engine_status(program_id: &str) -> EngineStatus {
    let destinations = example_config()
        .destinations
        .iter()
        .map(|d| DestinationStatus {
            id: d.id.clone(),
            state: DestinationState::Stopped,
            bytes_sent_total: 1234,
            failures_total: 0,
            dropped_units_total: 0,
        })
        .collect();
    EngineStatus {
        program_id: program_id.to_string(),
        uptime_ms: 10,
        delays: Default::default(),
        output_buffer: Default::default(),
        contingency_mode: Default::default(),
        ingest_health: IngestHealth::Locked,
        input_sync: Default::default(),
        audio_peak_dbfs: vec![-20.0; 16],
        liveness: Default::default(),
        destinations,
        audio_mapping: AudioMappingStatus {
            storage: MappingStorage::Saved,
            destinations: AudioMapping::from_config(&example_config())
                .destinations()
                .to_vec(),
        },
    }
}

#[derive(Clone)]
struct FakeEngine {
    status: Arc<Mutex<EngineStatus>>,
    commands: Arc<Mutex<Vec<EngineCommand>>>,
}

async fn fake_command(
    State(engine): State<FakeEngine>,
    Json(command): Json<EngineCommand>,
) -> Response {
    let mut status = engine.status.lock().unwrap();
    match &command {
        EngineCommand::Start => {
            for destination in &mut status.destinations {
                destination.state = DestinationState::Connecting;
            }
        }
        EngineCommand::SetDelays { delays } if delays.video_ms > 10_000 => {
            let body = Json(json!({ "error": "video delay out of range" }));
            return (StatusCode::UNPROCESSABLE_ENTITY, body).into_response();
        }
        EngineCommand::SetDelays { delays } => status.delays = *delays,
        EngineCommand::SetOutputBuffer { output_buffer } => {
            status.output_buffer.enabled = output_buffer.enabled;
            status.output_buffer.ms = output_buffer.ms;
        }
        EngineCommand::SetContingency { mode } => status.contingency_mode = *mode,
        EngineCommand::SetAudioMapping { update } => {
            status.audio_mapping.destinations = update.destinations.clone();
        }
        _ => {}
    }
    engine.commands.lock().unwrap().push(command);
    Json(status.clone()).into_response()
}

/// Starts a fake engine and returns it with its base URL and server task.
async fn spawn_engine(program_id: &str) -> (FakeEngine, String, tokio::task::JoinHandle<()>) {
    let engine = FakeEngine {
        status: Arc::new(Mutex::new(engine_status(program_id))),
        commands: Arc::default(),
    };
    let status = |State(engine): State<FakeEngine>| async move {
        Json(engine.status.lock().unwrap().clone())
    };
    let router = Router::new()
        .route("/v1/status", get(status))
        .route("/v1/command", post(fake_command))
        .with_state(engine.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, protect(router, Some(token())))
            .await
            .unwrap();
    });
    (engine, url, server)
}

fn store_for(engine_url: Option<&str>) -> ControlStore {
    let clients = engine_url
        .map(|url| EngineClient::new("pgm1", url, Some(token())).unwrap())
        .into_iter()
        .collect();
    ControlStore::new(&[example_config()], clients).expect("build store")
}

async fn send(
    store: &ControlStore,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, String) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {TOKEN}"))
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .unwrap();
    let app = build_router(store.clone(), Some(token()));
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

fn parse(body: &str) -> Value {
    serde_json::from_str(body).expect("JSON body")
}

#[tokio::test]
async fn requires_the_token_everywhere_but_healthz() {
    let app = build_router(store_for(None), Some(token()));
    let cases = [
        ("/healthz", StatusCode::OK),
        ("/api/v1/programs", StatusCode::UNAUTHORIZED),
        ("/api/v1/events", StatusCode::UNAUTHORIZED),
        ("/metrics", StatusCode::UNAUTHORIZED),
    ];
    for (uri, expected) in cases {
        let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected, "{uri}");
    }
}

#[tokio::test]
async fn mirrors_live_engine_status_without_secrets() {
    let (_engine, url, _server) = spawn_engine("pgm1").await;
    let store = store_for(Some(&url));
    store.poll("pgm1").await;
    let (status, body) = send(&store, Method::GET, "/api/v1/programs", None).await;
    assert_eq!(status, StatusCode::OK);
    let programs = parse(&body);
    assert_eq!(programs[0]["engine"]["link"], "online");
    assert_eq!(
        programs[0]["engine"]["status"]["audio_peak_dbfs"],
        serde_json::json!(vec![-20.0; 16])
    );
    assert_eq!(
        programs[0]["engine"]["status"]["ingest_health"]["status"],
        "locked"
    );
    assert!(!body.contains("PGM1_RTMP_A_KEY") && !body.contains(TOKEN));
}

#[tokio::test]
async fn forwards_commands_and_returns_the_confirmed_state() {
    let (engine, url, _server) = spawn_engine("pgm1").await;
    let store = store_for(Some(&url));
    let requests = [
        (Method::POST, "/api/v1/programs/pgm1/start", None),
        (
            Method::PATCH,
            "/api/v1/programs/pgm1/delays",
            Some(json!({"video_ms": 120, "audio_ms": 165})),
        ),
        (
            Method::PATCH,
            "/api/v1/programs/pgm1/output-buffer",
            Some(json!({"enabled": true})),
        ),
        (
            Method::POST,
            "/api/v1/programs/pgm1/contingency",
            Some(json!({"mode": "force_slate"})),
        ),
        (
            Method::POST,
            "/api/v1/programs/pgm1/destinations/rtmp-a/reconnect",
            None,
        ),
        (
            Method::PATCH,
            "/api/v1/programs/pgm1/audio/matrix",
            Some(json!({
                "destination_id": "rtmp-a", "input_channel": 1, "output_channel": 1,
                "gain_db": -3.0, "muted": false, "ramp_ms": 20
            })),
        ),
    ];
    let mut last = String::new();
    for (method, uri, body) in requests {
        let (status, body) = send(&store, method, uri, body).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        last = body;
    }
    assert_eq!(engine.commands.lock().unwrap().len(), 6);
    let live = &parse(&last)["engine"]["status"];
    assert_eq!(live["delays"]["audio_ms"], 165);
    assert_eq!(live["output_buffer"]["enabled"], true);
    assert_eq!(live["output_buffer"]["ms"], 50);
    assert_eq!(live["contingency_mode"], "force_slate");
    assert_eq!(live["destinations"][0]["state"]["state"], "connecting");
}

#[tokio::test]
async fn reads_replaces_and_resets_the_audio_mapping() {
    let (engine, url, _server) = spawn_engine("pgm1").await;
    let store = store_for(Some(&url));
    let uri = "/api/v1/programs/pgm1/audio/mapping";
    let (status, body) = send(&store, Method::GET, uri, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut mapping = parse(&body);
    assert_eq!(mapping["storage"], "saved");

    mapping["destinations"][0]["tracks"][0]["L"] = json!([{ "channel": 2, "gain_db": -3.0 }]);
    let wanted = json!({ "destinations": mapping["destinations"] });
    let (status, body) = send(&store, Method::PUT, uri, Some(wanted.clone())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, body) = send(&store, Method::GET, uri, None).await;
    assert_eq!(parse(&body)["destinations"], wanted["destinations"]);

    let (status, _) = send(&store, Method::DELETE, uri, None).await;
    assert_eq!(status, StatusCode::OK);
    let unknown = json!({ "destinations": [{ "id": "nope", "tracks": [] }] });
    let (status, _) = send(&store, Method::PUT, uri, Some(unknown)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let commands = engine.commands.lock().unwrap();
    assert!(matches!(
        commands[..],
        [
            EngineCommand::SetAudioMapping { .. },
            EngineCommand::ResetAudioMapping
        ]
    ));
}

#[tokio::test]
async fn never_reports_success_without_an_engine() {
    let start = "/api/v1/programs/pgm1/start";
    let (status, _) = send(&store_for(None), Method::POST, start, None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _) = send(&store_for(Some(UNUSED_ADDRESS)), Method::POST, start, None).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn drops_live_status_when_the_engine_disappears() {
    let (_engine, url, server) = spawn_engine("pgm1").await;
    // One connection per poll: a pooled one would outlive the aborted listener.
    let store = store_for(Some(&url));
    store.poll("pgm1").await;
    let (_, metrics) = send(&store, Method::GET, "/metrics", None).await;
    assert!(metrics.contains("bme_engine_up{program=\"pgm1\"} 1"));
    assert!(metrics.contains("bme_program_ingest_locked{program=\"pgm1\"} 1"));

    server.abort();
    let _ = server.await;
    let gone = store_for(Some(&url));
    gone.poll("pgm1").await;
    let (_, metrics) = send(&gone, Method::GET, "/metrics", None).await;
    assert!(metrics.contains("bme_engine_up{program=\"pgm1\"} 0"));
    assert!(!metrics.contains("bme_program_ingest_locked{"));
}

#[tokio::test]
async fn refuses_to_command_an_engine_running_another_program() {
    let (engine, url, _server) = spawn_engine("pgm2").await;
    let store = store_for(Some(&url));
    let (status, body) = send(&store, Method::POST, "/api/v1/programs/pgm1/stop", None).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body.contains("pgm2"), "{body}");
    assert!(engine.commands.lock().unwrap().is_empty());
}

#[tokio::test]
async fn maps_rejections_and_unknown_targets_to_client_errors() {
    let (engine, url, _server) = spawn_engine("pgm1").await;
    let store = store_for(Some(&url));
    let too_long = Some(json!({"video_ms": 60_000, "audio_ms": 0}));
    let (status, body) = send(
        &store,
        Method::PATCH,
        "/api/v1/programs/pgm1/delays",
        too_long,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("out of range"));
    for uri in [
        "/api/v1/programs/nope/start",
        "/api/v1/programs/pgm1/destinations/nope/stop",
    ] {
        let (status, _) = send(&store, Method::POST, uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
    }
    assert!(engine.commands.lock().unwrap().is_empty());
}

#[tokio::test]
async fn groups_every_prometheus_family_once() {
    let (_engine, url, _server) = spawn_engine("pgm1").await;
    let store = store_for(Some(&url));
    store.poll("pgm1").await;
    let (_, metrics) = send(&store, Method::GET, "/metrics", None).await;
    let mut finished: Vec<&str> = Vec::new();
    for line in metrics.lines().filter(|l| !l.starts_with('#')) {
        let name = line.split('{').next().unwrap();
        if finished.last() != Some(&name) {
            assert!(!finished.contains(&name), "{name} is split");
            finished.push(name);
        }
    }
    assert!(finished.len() > 15);
}

#[test]
fn rejects_ambiguous_engine_wiring() {
    let client = |id: &str| EngineClient::new(id, UNUSED_ADDRESS, None).unwrap();
    let cfg = example_config();
    let one = std::slice::from_ref(&cfg);
    assert!(ControlStore::new(one, vec![client("other")]).is_err());
    assert!(ControlStore::new(one, vec![client("pgm1"), client("pgm1")]).is_err());
    assert!(ControlStore::new(&[cfg.clone(), cfg], vec![]).is_err());
}
