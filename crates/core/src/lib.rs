//! Core domain contracts, typed configuration validation, delay planning,
//! URI guards, and best-effort secret redaction for `broadcast-multiencoder`.
//!
//! Pure library shared by `bme-engine` (media process) and `bme-control` (control API).
//! It performs no network or GStreamer I/O so both processes enforce the same rules.
//!
//! Licensed under `GPL-2.0-or-later`.

pub mod alarms;
pub mod audio_mapping;
pub mod config;
pub mod contracts;
pub mod delay;
pub mod error;
pub mod media;
pub mod redaction;
pub mod srt_uri;

pub use alarms::{Alarm, AlarmBook, AlarmChange, AlarmCode, Severity};
pub use audio_mapping::{
    AudioMapping, AudioMappingStatus, AudioMappingUpdate, DestinationMapping, MappingStorage,
    TrackMapping, DEFAULT_RAMP_MS,
};
pub use config::{
    AudioLayout, ChannelContribution, ChromaSubsampling, ColorSpace, DestinationConfig,
    DestinationProtocol, InterlacePolicy, ProgramConfig, RateControlMode, ReconnectPolicy,
    RestartPolicy, SrtMode, VideoCodec, VideoEncoder, VideoProfile,
};
pub use contracts::{
    AudioGainMatrix, ContingencyMode, DestinationAction, DestinationState, DestinationStatus,
    EngineCommand, EngineStatus, IngestHealth, InputSyncStatus, LivenessMetrics,
    OutputBufferStatus, PreviousRun, RecoveryStatus, SrtLinkStatus, SyncLevel, AAC_FRAME_SAMPLES,
    CANONICAL_AUDIO_SAMPLE_RATE_HZ, MAX_DISCRETE_CHANNELS,
};
pub use delay::{validate_delays, DelayConfig, OutputBufferConfig, MAX_DELAY_MS};
pub use error::CoreError;
pub use media::{FrameRate, Resolution, VideoFormat};
pub use redaction::redact_secrets;
pub use srt_uri::{
    validate_rtmp_uri, validate_srt_uri, with_default_srt_latency, DEFAULT_SRT_LATENCY_MS,
};
