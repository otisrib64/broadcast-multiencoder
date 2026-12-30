//! Shared error type for `bme-core` and engine command boundaries.
//!
//! Returned during YAML/JSON config loading, SRT/RTMP URI validation, live audio
//! and delay command validation, and command rejection once engine shutdown begins.

use thiserror::Error;

/// Domain errors returned by config, URI, live command validation, and engine shutdown paths.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CoreError {
    #[error("unsupported config_version {0}: expected 1")]
    UnsupportedConfigVersion(u32),

    #[error("invalid SRT URI: {0}")]
    InvalidSrtUri(String),

    #[error("invalid RTMP URI: {0}")]
    InvalidRtmpUri(String),

    /// Interlaced video draws half-frames per field; ITU-R BT.2100 HDR forbids interlacing.
    #[error("interlaced HDR is prohibited by ITU-R BT.2100 (format={format}, color={color})")]
    ProhibitedInterlacedHdr { format: String, color: String },

    /// Classic RTMP lacks HDR signaling; HDR needs Enhanced RTMP (`ertmp`) or SRT.
    #[error("classic RTMP destination '{destination}' cannot carry HDR color '{color}'; use eRTMP or SRT")]
    ProhibitedClassicRtmpHdr { destination: String, color: String },

    #[error("destination '{destination}' references unknown video profile '{profile}'")]
    UnknownVideoProfile {
        destination: String,
        profile: String,
    },

    #[error("duplicate destination id '{0}'")]
    DuplicateDestinationId(String),

    #[error("invalid channel number {channel}: must be in 1..={max}")]
    InvalidChannelNumber { channel: u16, max: u16 },

    #[error("invalid {stream} delay {delay_ms}ms: must be in 0..={max_ms}ms")]
    InvalidDelayMs {
        stream: &'static str,
        delay_ms: u32,
        max_ms: u32,
    },

    #[error(
        "invalid video bitrate {bitrate_kbps} kbps in profile '{profile}': must be in 1..=1000000"
    )]
    InvalidBitrate { profile: String, bitrate_kbps: u32 },

    /// Video Buffering Verifier size (ms) outside `100..=10_000`; caps short-term bitrate spikes.
    #[error(
        "invalid VBV buffer {vbv_buffer_ms}ms in profile '{profile}': must be in 100..=10000ms"
    )]
    InvalidVbvBufferMs { profile: String, vbv_buffer_ms: u32 },

    /// Fixed muxrate (constant container bitrate) applies only to MPEG-TS over SRT, not FLV/RTMP.
    #[error("transport_bitrate_kbps is only supported on MPEG-TS (srt) destinations, not '{protocol}' in '{destination}'")]
    UnsupportedTransportBitrate {
        destination: String,
        protocol: String,
    },

    /// Fixed MPEG-TS bitrate (kbps) leaves <5% headroom for packet headers, tables, and padding.
    #[error("transport_bitrate_kbps ({transport_kbps} kbps) in '{destination}' is below minimum {min_required_kbps} kbps (video + audio + 5% MPEG-TS overhead)")]
    TransportBitrateTooLow {
        destination: String,
        transport_kbps: u32,
        min_required_kbps: u32,
    },

    /// Config must reference an uppercase env var name, never an inline URL, key, or passphrase.
    #[error("invalid env var reference in '{field}': must be uppercase ASCII identifier, never a literal URL or secret")]
    InvalidEnvVarRef { field: String },

    #[error("invalid reconnect backoff in '{destination}': initial ({initial_ms}ms) must be > 0 and <= max ({max_ms}ms)")]
    InvalidBackoffRange {
        destination: String,
        initial_ms: u64,
        max_ms: u64,
    },

    #[error("invalid '{field}': {reason}")]
    InvalidField { field: String, reason: String },

    #[error("program must define at least one destination")]
    EmptyDestinations,

    #[error("parse YAML config: {0}")]
    YamlParse(String),

    /// Returned by `Engine::execute`, `MappingStore::save`, and `StopStore::record` on shutdown.
    #[error("the engine is ending: the command was not applied")]
    ShuttingDown,

    #[error("read config file '{path}': {message}")]
    Io { path: String, message: String },
}

impl CoreError {
    pub fn invalid_field(field: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::InvalidField {
            field: field.into(),
            reason: reason.into(),
        }
    }
}
