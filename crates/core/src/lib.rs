//! Core domain contracts, typed configuration validation, delay planning,
//! URI guards, and fail-closed secret redaction for `broadcast-multiencoder`.
//!
//! Licensed under `Apache-2.0 OR MIT` (Zero-GPL).

pub mod config;
pub mod contracts;
pub mod delay;
pub mod error;
pub mod redaction;
pub mod srt_uri;

pub use config::{
    ChromaSubsampling, ColorSpace, DestinationConfig, DestinationProtocol, InterlacePolicy,
    ProgramConfig, RateControlMode, ReconnectPolicy, VideoCodec, VideoEncoder, VideoProfile,
};
pub use contracts::{
    AudioBus, AudioBusSpec, AudioGainMatrix, ContingencyMode, DelayController, DestinationSink,
    DestinationState, ExecutionMode, IngestAdapter, IngestHealth, LivenessMetrics,
    ProgramTelemetryReport, VideoCaps, VideoGraph,
};
pub use delay::{validate_delays, DelayConfig, DelayPlan, DELAY_QUEUE_HEADROOM_MS, MAX_DELAY_MS};
pub use error::CoreError;
pub use redaction::redact_secrets;
pub use srt_uri::{validate_rtmp_uri, validate_srt_uri};
