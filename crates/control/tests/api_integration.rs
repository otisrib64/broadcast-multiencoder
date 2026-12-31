//! Exercise the control API against a local test engine.
//! All tests in this process share one event history.

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bme_control::{build_router, ControlStore, EngineClient};
use bme_core::{
    Alarm, AlarmCode, AudioMapping, AudioMappingStatus, DestinationState, DestinationStatus,
    EngineCommand, EngineStatus, IngestHealth, MappingStorage, ProgramConfig, Severity,
};
use bme_service::events::EventQuery;
use bme_service::{error_body, protect, ApiToken, MAPPING_CHANGED};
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
            srt: None,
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
        audio_mapping: AudioMappingStatus::new(
            MappingStorage::Saved,
            &AudioMapping::from_config(&example_config()),
        ),
        recovery: Default::default(),
        input_srt: None,
        alarms: vec![],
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
            let mut mapping = AudioMapping::from_config(&example_config());
            for destination in &status.audio_mapping.destinations {
                mapping.replace(destination).unwrap();
            }
            match mapping.updated(update) {
                Ok(next) => {
                    status.audio_mapping = AudioMappingStatus::new(MappingStorage::Saved, &next);
                }
                Err(err) => {
                    let body = error_body(MAPPING_CHANGED, &err.to_string());
                    return (StatusCode::CONFLICT, body).into_response();
                }
            }
        }
        _ => {}
    }
    engine.commands.lock().unwrap().push(command);
    Json(status.clone()).into_response()
}

/// Run 7 always has two events. A reader from another run gets both.
async fn fake_events(Query(query): Query<EventQuery>) -> Json<Value> {
    let is_known = query.run_id == Some(7);
    let events: Vec<_> = [1, 2]
        .into_iter()
        .filter(|id| !is_known || *id > query.after)
        .map(|id| {
            json!({
                "id": id, "at_ms": 1000 + id, "level": "ERROR", "type": "alarm_raised",
                "details": { "code": "input_lost" }
            })
        })
        .collect();
    Json(json!({ "run_id": 7, "events": events, "missed": 0, "next_after": 2 }))
}

async fn spawn_engine(program_id: &str) -> (FakeEngine, String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (engine, server) = serve_engine(program_id, listener);
    (engine, url, server)
}

fn serve_engine(
    program_id: &str,
    listener: TcpListener,
) -> (FakeEngine, tokio::task::JoinHandle<()>) {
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
        .route("/v1/config", get(|| async { Json(example_config()) }))
        .route(
            "/v1/info",
            get(|| async { Json(json!({ "version": "fake" })) }),
        )
        .route("/v1/events", get(fake_events))
        .with_state(engine.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, protect(router, Some(token())))
            .await
            .unwrap();
    });
    (engine, server)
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
async fn refuses_a_mapping_edited_by_somebody_else_in_between() {
    let (engine, url, _server) = spawn_engine("pgm1").await;
    let store = store_for(Some(&url));
    let uri = "/api/v1/programs/pgm1/audio/mapping";
    let (_, body) = send(&store, Method::GET, uri, None).await;
    let read = parse(&body);
    let edit = |gain_db: f64| {
        let mut destinations = json!([read["destinations"][0]]);
        destinations[0]["tracks"][0]["L"] = json!([{ "channel": 2, "gain_db": gain_db }]);
        json!({ "destinations": destinations, "if_revision": read["revision"] })
    };
    let (status, body) = send(&store, Method::PUT, uri, Some(edit(-3.0))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = send(&store, Method::PUT, uri, Some(edit(-9.0))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(parse(&body)["code"], "mapping_changed");
    let on_air = &engine.status.lock().unwrap().audio_mapping.destinations[0];
    assert_eq!(on_air.tracks[0].left[0].gain_db, -3.0);
}

#[tokio::test]
async fn names_the_channels_even_without_an_engine() {
    let store = store_for(Some(UNUSED_ADDRESS));
    let (_, body) = send(&store, Method::GET, "/api/v1/programs/pgm1", None).await;
    let names = json!(example_config().channels);
    assert!(!names.as_object().unwrap().is_empty());
    assert_eq!(parse(&body)["channels"], names);
}

#[tokio::test]
async fn gives_every_refusal_a_code() {
    let unwired = store_for(None);
    let silent = store_for(Some(UNUSED_ADDRESS));
    let (delays, start) = (
        "/api/v1/programs/pgm1/delays",
        "/api/v1/programs/pgm1/start",
    );
    let wrong_field = Some(json!({ "video": 3 }));
    let cases = [
        (
            &unwired,
            Method::POST,
            "/api/v1/programs/no/start",
            None,
            "program_not_found",
        ),
        (
            &unwired,
            Method::POST,
            "/api/v1/programs/pgm1/destinations/no/stop",
            None,
            "destination_not_found",
        ),
        (&unwired, Method::POST, start, None, "engine_not_configured"),
        (&silent, Method::POST, start, None, "engine_unreachable"),
        (&unwired, Method::PATCH, delays, wrong_field, "invalid_body"),
        (&unwired, Method::PUT, start, None, "method_not_allowed"),
    ];
    for (store, method, uri, body, code) in cases {
        let (_, answer) = send(store, method, uri, body).await;
        assert_eq!(parse(&answer)["code"], code, "{uri}: {answer}");
    }
}

#[tokio::test]
async fn records_who_sent_a_command() {
    let mut cfg = example_config();
    cfg.program.id = "signed".into();
    let (_engine, url, _server) = spawn_engine("signed").await;
    let client = EngineClient::new("signed", &url, Some(token())).unwrap();
    let app = build_router(
        ControlStore::new(&[cfg], vec![client]).unwrap(),
        Some(token()),
    );
    for (name, expected) in [("João", StatusCode::OK), ("", StatusCode::BAD_REQUEST)] {
        let request = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/programs/signed/start")
            .header("authorization", format!("Bearer {TOKEN}"))
            .header("x-bme-operator", name.as_bytes())
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected, "'{name}'");
    }
    let page = bme_service::events::history().page(0, None, 2_000);
    let is_ours = |kind: &str, program: Option<&str>| {
        kind == "command_forwarded" && program == Some("signed")
    };
    let found = page
        .events
        .iter()
        .find(|e| is_ours(&e.kind, e.program.as_deref()));
    assert_eq!(found.expect("an event").details["operator"], "João");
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
    // A second store avoids reusing the first client's pooled keep-alive socket.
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

#[tokio::test]
async fn serves_every_operation_of_the_openapi_document() {
    let document: Value =
        serde_yaml_ng::from_str(include_str!("../openapi.yaml")).expect("valid YAML");
    let paths = document["paths"].as_object().expect("paths");
    // A known program without an engine gives 503 on a valid command route.
    let store = store_for(None);
    for (path, operations) in paths {
        let uri = path
            .replace("{id}", "pgm1")
            .replace("{dest_id}", "rtmp-a")
            .replace("{action}", "stop");
        let methods = operations.as_object().expect("operations").keys();
        for method in methods.filter(|key| *key != "parameters") {
            if uri == "/api/v1/events/stream" {
                continue;
            }
            let method: Method = method.to_uppercase().parse().unwrap();
            let (status, _) = send(&store, method.clone(), &uri, None).await;
            assert!(
                status != StatusCode::NOT_FOUND && status != StatusCode::METHOD_NOT_ALLOWED,
                "{method} {uri}: {status}"
            );
        }
    }
}

#[tokio::test]
async fn lists_the_alarms_of_every_program() {
    let (engine, url, _server) = spawn_engine("pgm1").await;
    engine.status.lock().unwrap().alarms = vec![Alarm {
        code: AlarmCode::DestinationDown,
        severity: Severity::Critical,
        destination: Some("rtmp-a".into()),
        reason: "refused".into(),
        since_ms: 5,
    }];
    let store = store_for(Some(&url));
    store.poll("pgm1").await;
    let (_, body) = send(&store, Method::GET, "/api/v1/alarms", None).await;
    let expected = json!([{
        "program": "pgm1", "code": "destination_down", "severity": "critical",
        "destination": "rtmp-a", "reason": "refused", "since_ms": 5
    }]);
    assert_eq!(parse(&body), expected);
    let (_, metrics) = send(&store, Method::GET, "/metrics", None).await;
    assert!(metrics.contains(
        "bme_alarm_active{program=\"pgm1\",alarm=\"destination_down\",severity=\"critical\",destination=\"rtmp-a\"} 1"
    ));
}

#[tokio::test]
async fn keeps_the_time_at_which_an_engine_stopped_answering() {
    let store = store_for(Some(UNUSED_ADDRESS));
    store.poll("pgm1").await;
    let (_, first) = send(&store, Method::GET, "/api/v1/alarms", None).await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    store.poll("pgm1").await;
    let (_, second) = send(&store, Method::GET, "/api/v1/alarms", None).await;
    let (first, second) = (parse(&first), parse(&second));
    assert_eq!(first[0]["code"], "engine_unreachable");
    assert!(first[0]["since_ms"].as_u64() > Some(0));
    assert_eq!(first[0]["since_ms"], second[0]["since_ms"]);
}

#[tokio::test]
async fn announces_once_that_an_engine_does_not_answer_and_when_it_does() {
    let mut cfg = example_config();
    cfg.program.id = "silent".into();
    let id = cfg.program.id.clone();
    let events = |kind: &str| {
        let page = bme_service::events::history().page(0, None, 2_000);
        let of_kind = |e: &&std::sync::Arc<bme_service::events::Event>| {
            e.kind == kind && e.program.as_deref() == Some("silent")
        };
        page.events.iter().filter(of_kind).count()
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let client = EngineClient::new(&id, &format!("http://{address}"), Some(token())).unwrap();
    let store = ControlStore::new(&[cfg], vec![client]).unwrap();
    store.poll(&id).await;
    store.poll(&id).await;
    assert_eq!((events("alarm_raised"), events("alarm_cleared")), (1, 0));
    let _engine = serve_engine(&id, TcpListener::bind(address).await.unwrap());
    store.poll(&id).await;
    assert_eq!((events("alarm_raised"), events("alarm_cleared")), (1, 1));
}

#[tokio::test]
async fn asks_the_engine_for_its_configuration() {
    let (_engine, url, _server) = spawn_engine("pgm1").await;
    let store = store_for(Some(&url));
    let uri = "/api/v1/programs/pgm1/config";
    let (status, body) = send(&store, Method::GET, uri, None).await;
    assert_eq!(status, StatusCode::OK);
    let config: ProgramConfig = serde_json::from_str(&body).expect("a program file");
    assert_eq!(config, example_config());
    let (_, body) = send(&store, Method::GET, "/api/v1/programs/pgm1/info", None).await;
    assert_eq!(parse(&body)["version"], "fake");
}

/// Another test deliberately raises a connection alarm in the shared history.
fn is_alarm_of_the_engine(event: &Value) -> bool {
    event["type"] == "alarm_raised" && event["details"]["code"] != "engine_unreachable"
}

/// Wait up to ten seconds for the requested number of engine alarms for pgm1.
async fn read_stream(store: &ControlStore, last_id: Option<&str>, wanted: usize) -> Vec<Value> {
    let mut request = Request::builder()
        .uri("/api/v1/events/stream")
        .header("authorization", format!("Bearer {TOKEN}"));
    if let Some(id) = last_id {
        request = request.header("last-event-id", id);
    }
    let app = build_router(store.clone(), Some(token()));
    let response = app
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let mut text = String::new();
    let mut found = Vec::new();
    let read = async {
        while found.len() < wanted {
            let frame = body.frame().await.expect("endless").unwrap();
            text.push_str(std::str::from_utf8(frame.data_ref().unwrap()).unwrap());
            found = text
                .lines()
                .filter_map(|line| line.strip_prefix("data: "))
                .map(parse)
                .filter(|event| event["program"] == "pgm1" && is_alarm_of_the_engine(event))
                .collect();
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), read)
        .await
        .expect("events in time");
    found
}

#[tokio::test]
async fn copies_the_events_of_the_engine_once_and_streams_them() {
    let (_engine, url, _server) = spawn_engine("pgm1").await;
    let store = store_for(Some(&url));
    store.spawn_pollers();
    let streamed = read_stream(&store, None, 2).await;
    assert_eq!(streamed[0]["at_ms"], 1001);
    assert_eq!(streamed[1]["details"]["code"], "input_lost");

    tokio::time::sleep(std::time::Duration::from_millis(1_200)).await;
    let (_, body) = send(&store, Method::GET, "/api/v1/events/history", None).await;
    let page = parse(&body);
    let alarms: Vec<_> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| is_alarm_of_the_engine(event))
        .collect();
    assert_eq!(alarms.len(), 2, "copied once: {alarms:?}");

    let last = format!("{}.{}", page["run_id"], streamed[0]["id"]);
    let resumed = read_stream(&store, Some(&last), 1).await;
    assert_eq!(resumed[0], streamed[1]);
}
