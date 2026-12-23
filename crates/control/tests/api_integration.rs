use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use bme_control::{build_router, ControlEvent, ControlStore, ProgramSummary};
use bme_core::{ContingencyMode, DestinationState, ExecutionMode, IngestHealth, ProgramConfig};
use http_body_util::BodyExt;
use serde_json::json;
use tower::ServiceExt;

fn example_store() -> ControlStore {
    let cfg = ProgramConfig::from_yaml_str(include_str!(
        "../../../config/examples/program-example.yaml"
    ))
    .expect("valid example config");
    ControlStore::from_configs(&[cfg])
}

fn baseline_8ch_store() -> ControlStore {
    let cfg = ProgramConfig::from_yaml_str(include_str!(
        "../../../config/examples/program-4x-8ch-cbr.yaml"
    ))
    .expect("valid 8ch baseline config");
    ControlStore::from_configs(&[cfg])
}

async fn send(
    app: axum::Router,
    method: Method,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    let req = match body {
        Some(val) => {
            builder = builder.header("content-type", "application/json");
            builder
                .body(Body::from(val.to_string()))
                .expect("build json request")
        }
        None => builder.body(Body::empty()).expect("build empty request"),
    };
    let resp = app.oneshot(req).await.expect("oneshot request");
    let status = resp.status();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    (
        status,
        String::from_utf8(bytes.to_vec()).expect("utf8 body"),
    )
}

#[tokio::test]
async fn serves_healthz_with_loaded_program_count() {
    let app = build_router(example_store());
    let (status, body) = send(app, Method::GET, "/healthz", None).await;
    assert_eq!(status, StatusCode::OK);
    let parsed: serde_json::Value = serde_json::from_str(&body).expect("parse healthz");
    assert_eq!(parsed["status"], "ok");
    assert_eq!(parsed["programs"], 1);
}

#[tokio::test]
async fn lists_programs_loaded_from_example_yaml_without_secrets() {
    let app = build_router(example_store());
    let (status, body) = send(app, Method::GET, "/api/v1/programs", None).await;
    assert_eq!(status, StatusCode::OK);

    let programs: Vec<ProgramSummary> = serde_json::from_str(&body).expect("parse program list");
    assert_eq!(programs.len(), 1);
    assert_eq!(programs[0].id, "pgm1");
    assert_eq!(programs[0].execution_mode, ExecutionMode::Simulated);
    assert_eq!(programs[0].destinations.len(), 3);
    assert!(!body.contains("PGM1_RTMP_A_KEY"));
    assert!(!body.contains("passphrase"));
}

#[tokio::test]
async fn starts_stops_switches_contingency_and_exports_consistent_prometheus_metrics() {
    let store = example_store();
    let mut events = store.subscribe();
    let app = build_router(store.clone());

    let (status, start_body) = send(
        app.clone(),
        Method::POST,
        "/api/v1/programs/pgm1/start",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let started: ProgramSummary = serde_json::from_str(&start_body).expect("parse started");
    assert!(started.running);
    assert_eq!(started.ingest_health, IngestHealth::Locked);
    assert!(matches!(
        events.try_recv(),
        Ok(ControlEvent::ProgramUpdated { .. })
    ));

    let (status, cont_body) = send(
        app.clone(),
        Method::POST,
        "/api/v1/programs/pgm1/contingency",
        Some(json!({ "mode": "force_slate" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let updated: ProgramSummary = serde_json::from_str(&cont_body).expect("parse contingency");
    assert_eq!(updated.contingency_mode, ContingencyMode::ForceSlate);
    assert!(updated.liveness.contingency_slate_active);

    let (status, metrics) = send(app.clone(), Method::GET, "/metrics", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(metrics.contains("bme_program_running{program=\"pgm1\"} 1"));
    assert!(metrics.contains("bme_program_ingest_locked{program=\"pgm1\"} 1"));
    assert!(metrics.contains("bme_contingency_slate_active{program=\"pgm1\"} 1"));
    assert!(metrics.contains(
        "bme_destination_state{program=\"pgm1\",destination=\"rtmp-a\",protocol=\"rtmp\",state=\"connecting\"} 1"
    ));
    assert!(metrics.contains(
        "bme_destination_state{program=\"pgm1\",destination=\"rtmp-a\",protocol=\"rtmp\",state=\"stopped\"} 0"
    ));

    let (status, stop_body) = send(
        app.clone(),
        Method::POST,
        "/api/v1/programs/pgm1/stop",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let stopped: ProgramSummary = serde_json::from_str(&stop_body).expect("parse stopped");
    assert!(!stopped.running);
    assert!(matches!(stopped.ingest_health, IngestHealth::Lost { .. }));
    assert!(!stopped.liveness.contingency_slate_active);
}

#[tokio::test]
async fn updates_independent_av_delays_and_exports_metrics() {
    let store = baseline_8ch_store();
    let mut events = store.subscribe();
    let app = build_router(store);

    let (status, body) = send(
        app.clone(),
        Method::PATCH,
        "/api/v1/programs/pgm1/delays",
        Some(json!({ "video_ms": 120, "audio_ms": 165 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let updated: ProgramSummary = serde_json::from_str(&body).expect("parse delay update");
    assert_eq!(updated.delays.video_ms, 120);
    assert_eq!(updated.delays.audio_ms, 165);
    assert!(matches!(
        events.try_recv(),
        Ok(ControlEvent::DelaysUpdated { .. })
    ));

    let (status, metrics) = send(app.clone(), Method::GET, "/metrics", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(metrics.contains("bme_program_video_delay_ms{program=\"pgm1\"} 120"));
    assert!(metrics.contains("bme_program_audio_delay_ms{program=\"pgm1\"} 165"));
    assert!(metrics.contains(
        "bme_destination_video_bitrate_kbps{program=\"pgm1\",destination=\"srt-8ch-cbr\"} 6000"
    ));
    assert!(metrics.contains(
        "bme_destination_transport_bitrate_kbps{program=\"pgm1\",destination=\"srt-8ch-cbr\"} 8000"
    ));

    let (status, _) = send(
        app,
        Method::PATCH,
        "/api/v1/programs/pgm1/delays",
        Some(json!({ "video_ms": 99999, "audio_ms": 0 })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn ingests_live_engine_telemetry_and_redacts_error_secrets() {
    let app = build_router(baseline_8ch_store());

    let (status, body) = send(
        app.clone(),
        Method::POST,
        "/api/v1/internal/programs/pgm1/telemetry",
        Some(json!({
            "running": true,
            "ingest_health": { "status": "locked" },
            "liveness": {
                "input_last_frame_age_ms": 16,
                "encoded_last_packet_age_ms": 18,
                "contingency_slate_active": false,
                "nvenc_active_sessions": 1,
                "process_open_fds": 64
            },
            "destination_states": [
                {
                    "id": "srt-8ch-cbr",
                    "state": { "state": "streaming", "bytes_sent": 4096000 }
                },
                {
                    "id": "rtmp-primary",
                    "state": {
                        "state": "reconnecting",
                        "attempt": 2,
                        "next_retry_ms": 2000,
                        "last_error_redacted": "rtmp://ingest.local/live/secret-stream-key failed"
                    }
                }
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("secret-stream-key"));

    let prog: ProgramSummary = serde_json::from_str(&body).expect("parse telemetry response");
    assert_eq!(prog.execution_mode, ExecutionMode::LiveEngine);
    assert_eq!(prog.liveness.nvenc_active_sessions, 1);

    let (status, metrics) = send(app, Method::GET, "/metrics", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(metrics.contains("bme_nvenc_active_sessions{program=\"pgm1\"} 1"));
    assert!(metrics.contains(
        "bme_destination_bytes_sent_total{program=\"pgm1\",destination=\"srt-8ch-cbr\"} 4096000"
    ));
}

#[tokio::test]
async fn controls_single_destination_without_affecting_siblings() {
    let store = example_store();
    let app = build_router(store.clone());

    let _ = send(
        app.clone(),
        Method::POST,
        "/api/v1/programs/pgm1/start",
        None,
    )
    .await;
    let (status, _) = send(
        app.clone(),
        Method::POST,
        "/api/v1/programs/pgm1/destinations/rtmp-a/stop",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = send(app, Method::GET, "/api/v1/programs/pgm1", None).await;
    assert_eq!(status, StatusCode::OK);
    let prog: ProgramSummary = serde_json::from_str(&body).expect("parse program");
    let rtmp_a = prog.destinations.iter().find(|d| d.id == "rtmp-a").unwrap();
    let rtmp_b = prog.destinations.iter().find(|d| d.id == "rtmp-b").unwrap();
    let srt = prog
        .destinations
        .iter()
        .find(|d| d.id == "srt-16ch")
        .unwrap();
    assert_eq!(rtmp_a.state, DestinationState::Stopped);
    assert_eq!(rtmp_b.state, DestinationState::Connecting);
    assert_eq!(srt.state, DestinationState::Connecting);
}

#[tokio::test]
async fn returns_404_for_unknown_program_or_destination() {
    let app = build_router(example_store());
    let (status, _) = send(app.clone(), Method::GET, "/api/v1/programs/missing", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = send(
        app,
        Method::POST,
        "/api/v1/programs/pgm1/destinations/unknown/reconnect",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn validates_audio_matrix_channel_bounds() {
    let app = build_router(example_store());

    let (status, _) = send(
        app.clone(),
        Method::PATCH,
        "/api/v1/programs/pgm1/audio/matrix",
        Some(json!({
            "destination_id": "rtmp-a",
            "input_channel": 1,
            "output_channel": 2,
            "gain_db": -3.0,
            "muted": false,
            "ramp_ms": 20
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = send(
        app,
        Method::PATCH,
        "/api/v1/programs/pgm1/audio/matrix",
        Some(json!({
            "destination_id": "rtmp-a",
            "input_channel": 0,
            "output_channel": 2,
            "gain_db": 0.0,
            "muted": false,
            "ramp_ms": 20
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
