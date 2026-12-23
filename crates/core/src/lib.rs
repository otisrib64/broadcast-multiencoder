//! Core domain model, fail-closed secret redaction, URI guards, validated
//! program configuration, and the 4 zero-debt media pipeline contracts.

pub mod config;
pub mod contracts;
pub mod error;
pub mod redaction;
pub mod srt_uri;

pub use config::{next_backoff_ms, ProgramConfig};
pub use contracts::{
    AudioBus, AudioBusSpec, AudioGainMatrix, ContingencyMode, DestinationSink, DestinationState,
    IngestAdapter, IngestHealth, LivenessMetrics, VideoCaps, VideoGraph,
};
pub use error::CoreError;
pub use redaction::redact_secrets;
pub use srt_uri::{validate_rtmp_uri, validate_srt_uri};
