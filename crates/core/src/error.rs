use thiserror::Error;

/// Domain errors returned at configuration and URI validation boundaries.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CoreError {
    #[error("unsupported config_version {0}: expected 1")]
    UnsupportedConfigVersion(u32),

    #[error("invalid SRT URI: {0}")]
    InvalidSrtUri(String),

    #[error("invalid RTMP URI: {0}")]
    InvalidRtmpUri(String),

    #[error("interlaced HDR is prohibited by ITU-R BT.2100 (format={format}, color={color})")]
    ProhibitedInterlacedHdr { format: String, color: String },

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

    #[error("invalid env var reference in '{field}': must be uppercase ASCII identifier, never a literal URL or secret")]
    InvalidEnvVarRef { field: String },

    #[error("invalid reconnect backoff in '{destination}': initial ({initial_ms}ms) must be > 0 and <= max ({max_ms}ms)")]
    InvalidBackoffRange {
        destination: String,
        initial_ms: u64,
        max_ms: u64,
    },

    #[error("program must define at least one destination")]
    EmptyDestinations,

    #[error("parse YAML config: {0}")]
    YamlParse(String),

    #[error("read config file '{path}': {message}")]
    Io { path: String, message: String },
}
